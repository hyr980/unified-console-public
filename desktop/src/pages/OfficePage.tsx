import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type DragEvent,
} from 'react';
import {
  Archive,
  ArrowDown,
  ArrowUp,
  BrainCircuit,
  Camera,
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  CornerUpLeft,
  ExternalLink,
  FileText,
  Filter,
  Folder,
  FolderOpen,
  Hash,
  History,
  ImagePlus,
  Link2,
  Loader2,
  MessageSquare,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Unlink,
  Users,
  X,
} from 'lucide-react';
import {
  archiveOfficeV2Room,
  bindOfficeV2RoomMember,
  registerControlSession,
  fetchAgentWorkspaces,
  fetchBindingsState,
  fetchOfficeV2ArchiveMessages,
  fetchOfficeV2EventsTicket,
  fetchOfficeV2MessageDeliveries,
  fetchOfficeV2RoomMembers,
  fetchOfficeV2RoomMessages,
  fetchOfficeV2Rooms,
  fetchOfficeV2Workspaces,
  markOfficeV2RoomRead,
  officeV2RoomHandover,
  openExternalPath,
  pickFolder,
  readImageDataUrl,
  readOfficeMd,
  recheckOfficeV2Delivery,
  registerOfficeV2Workspace,
  removeOfficeV2RoomMember,
  upsertOfficeV2RoomMember,
  saveOfficeImage,
  saveOfficeMd,
  sendOfficeV2RoomMessage,
  setWakeSync,
  subscribeOfficeV2Events,
  type WakePurpose,
} from '../api/client';
import type {
  AgentWorkspaceGroup,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  OfficeV2Delivery,
  OfficeV2DeliveryStatus,
  OfficeV2Event,
  OfficeV2MemberKind,
  OfficeV2Message,
  OfficeV2ReplyPolicy,
  OfficeV2Room,
  OfficeV2RoomMember,
  OfficeV2Workspace,
} from '../api/types';
import { usePresence } from '../hooks/usePresence';
import { bindLocalOfficeSessionWithRecovery } from '../components/officeSessionBind';
import { ContextRing } from '../components/ContextRing';
import type { ContextRingSample } from '../components/contextRingState';
import {
  classifyMemberById,
  type MemberClassificationEvidence,
} from '../utils/memberClassification';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { UcGlassSelect } from '../components/UcGlassSelect';
import './office.css';
import { copyText } from '../utils/clipboard';

export interface TaskAssignPayload {
  title: string;
  assigneeId: OfficeMember['id'];
  timeoutMinutes: number;
  note: string;
}

interface OfficePageProps {
  entered: boolean;
  bootHydrateEpoch?: number;
  onFirstScreenReady?: (epoch: number) => void;
  navCollapsed?: boolean;
  bossName: string;
  bossAvatarUrl?: string;
  bossAvatarFallbackUrl?: string;
  bossAvatarFromGitHub?: boolean;
  members: OfficeMember[];
  memberEvidence?:
    | Map<string, MemberClassificationEvidence>
    | Record<string, MemberClassificationEvidence>
    | null;
  contextSnapshots?: Record<string, ContextRingSample>;
  contextReadFailed?: boolean;
  messages: OfficeMessage[];
  tasks: OfficeTask[];
  alerts: OfficeAlert[];
  onSendMessage: (
    text: string,
    to: string[],
    task?: TaskAssignPayload,
    images?: OfficeImageAttachment[],
  ) => void | Promise<'sent' | 'local' | 'failed'>;
  onLoadMore: () => void | Promise<void>;
  hasMoreMessages: boolean;
  onAckAlert: (subId: string) => void;
  onMemberAction: (memberId: OfficeMember['id'], action: 'wake' | 'status' | 'kick' | 'bind' | 'unbind') => void;
  onBindSession: (
    memberId: OfficeMember['id'],
    sessionId: string,
    workspace?: string,
    purpose?: WakePurpose,
  ) => Promise<boolean>;
  onUpdateMemberAvatar: (memberId: OfficeMember['id'] | 'boss', dataUrl: string | null) => void;
  onUpdateMemberNick: (memberId: OfficeMember['id'] | 'boss', nick: string) => void;
  onTaskAction: (taskId: string, action: 'reassign' | 'over', targetMemberId?: string) => void;
  onJumpMemberPermanent: (memberId: OfficeMember['id']) => void;
  onNotify: (msg: string) => void;
}

type InspectorMode = 'slots' | 'search';
type NonOfficePurpose = 'garden' | 'media';
type DeliveryBucket = 'partial' | 'unknown' | 'ledgered' | 'in_flight' | 'delivered' | 'failed';

const REPLY_POLICY_OPTIONS: Array<{ value: OfficeV2ReplyPolicy; label: string }> = [
  { value: 'silent', label: '不唤醒，下次一起看' },
  { value: 'needed', label: '唤醒，需回复' },
  { value: 'none', label: '唤醒，无需回复' },
];

const DELIVERY_BUCKET_META: Record<DeliveryBucket, { label: string; color: string; bg: string; border: string }> = {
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

const LOBBY_FALLBACK: OfficeV2Room = {
  id: 'room_lobby',
  workspace_id: 'ws_lobby',
  name: '大厅',
  topic: '',
  archived: false,
  created_at: '',
  updated_at: '',
};

function mapDeliveryBucket(status: OfficeV2DeliveryStatus): DeliveryBucket {
  if (status === 'unknown') return 'unknown';
  if (status === 'delivered') return 'delivered';
  if (status === 'accepted' || status === 'queued') return 'in_flight';
  if (status === 'ledgered') return 'ledgered';
  return 'failed';
}

function summarizeDeliveries(deliveries: OfficeV2Delivery[]): DeliveryBucket {
  const states = new Set(deliveries.map(d => mapDeliveryBucket(d.status)));
  if (states.has('in_flight')) return 'in_flight';
  if (states.has('delivered')) return states.size > 1 ? 'partial' : 'delivered';
  if (states.has('unknown')) return 'unknown';
  if (states.has('failed')) return 'failed';
  return 'ledgered';
}

function isLobbyRoom(room: OfficeV2Room): boolean {
  // Match the reserved backend identity, not a user-chosen workspace label.
  return room.id === 'room_lobby' && room.workspace_id === 'ws_lobby';
}

// Match OfficeV2Store's lexical comparison for drive paths and UNC shares.
function workspacePathKey(path: string): string {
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

function normalizeRoomName(name: string): string {
  const clean = name.replace(/^#/, '').trim();
  return clean || '未命名';
}

function isBossSender(agentId: string): boolean {
  const low = agentId.trim().toLowerCase();
  return low === 'boss' || low === 'user' || low === 'laoda' || low === 'human' || low === '老大';
}

function formatClockTime(raw?: string): string {
  if (!raw) return '';
  if (/^\d{2}:\d{2}/.test(raw)) return raw.slice(0, 5);
  const d = new Date(raw);
  if (Number.isNaN(d.getTime())) return raw.slice(0, 16);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function formatSessionTime(ts?: number): string {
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

function extractImageAttachments(raw: unknown): OfficeImageAttachment[] {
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

function extractArchiveFields(item: Record<string, unknown>, idx: number): {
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

function fileToDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('读取失败'));
    reader.readAsDataURL(file);
  });
}

function cropFileToAvatarPng(file: File, size = 160): Promise<string> {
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

function splitBubbleText(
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

function extractAttachedMdPath(text: string): { name: string; path: string } | null {
  const m = text.match(/\[附件MD:\s*([^\]]+)\]/);
  if (!m) return null;
  const p = m[1].trim();
  const name = p.split(/[\\/]/).pop() || 'message.md';
  return { name, path: p };
}

function extractMdFileRefs(text: string): Array<{ name: string; path: string }> {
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

function BubbleImageItem({
  img,
  onPreview,
}: {
  img: OfficeImageAttachment;
  onPreview: (src: string, path: string, name: string) => void;
}) {
  const [src, setSrc] = useState<string | null>(img.dataUrl ?? null);

  useEffect(() => {
    if (img.dataUrl) {
      setSrc(img.dataUrl);
      return;
    }
    let cancelled = false;
    readImageDataUrl(img.path).then((url) => {
      if (!cancelled && url) setSrc(url);
    });
    return () => {
      cancelled = true;
    };
  }, [img.dataUrl, img.path]);

  if (!src) {
    return (
      <button
        type="button"
        className="ghost-btn"
        style={{ fontSize: 11.5, padding: '6px 10px' }}
        onClick={() => void openExternalPath(img.path)}
        title={img.name}
      >
        <ImagePlus size={12} />
        <span>{img.name}</span>
      </button>
    );
  }

  return (
    <button
      type="button"
      onClick={() => onPreview(src, img.path, img.name)}
      title={img.name}
      style={{
        padding: 0,
        borderRadius: 'var(--radius-control)',
        overflow: 'hidden',
        border: '1px solid var(--border-glass)',
        background: 'var(--surface-subtle)',
        cursor: 'zoom-in',
        maxWidth: 260,
        maxHeight: 200,
        display: 'block',
      }}
    >
      <img
        src={src}
        alt={img.name}
        style={{
          display: 'block',
          maxWidth: 260,
          maxHeight: 200,
          objectFit: 'cover',
        }}
      />
    </button>
  );
}

interface SlotRow {
  agentId: string;
  name: string;
  short: string;
  avatarUrl?: string;
  online: boolean;
  kind: OfficeV2MemberKind;
  activeSessionId: string;
  handoverInProgress: boolean;
  handoverToken: string;
  wakeMode?: OfficeV2RoomMember['wake_mode'];
  legacyMember: OfficeMember | null;
  roomMember: OfficeV2RoomMember | null;
}

export function OfficePage({
  entered,
  bootHydrateEpoch = 0,
  onFirstScreenReady,
  navCollapsed = false,
  bossName,
  bossAvatarUrl,
  bossAvatarFallbackUrl,
  bossAvatarFromGitHub = false,
  members,
  memberEvidence,
  contextSnapshots,
  contextReadFailed = false,
  messages: _legacyMessages,
  tasks: _tasks,
  alerts: _alerts,
  onSendMessage: _onSendMessage,
  onLoadMore: _onLoadMore,
  hasMoreMessages: _hasMoreMessages,
  onAckAlert: _onAckAlert,
  onMemberAction,
  onBindSession,
  onUpdateMemberAvatar,
  onUpdateMemberNick,
  onTaskAction: _onTaskAction,
  onJumpMemberPermanent,
  onNotify,
}: OfficePageProps) {
  // Suppress unused-prop warnings while keeping full App.tsx prop compatibility
  void _legacyMessages;
  void _tasks;
  void _alerts;
  void _onSendMessage;
  void _onLoadMore;
  void _hasMoreMessages;
  void _onAckAlert;
  void _onTaskAction;

  // Distinguish initial boot / splash replay (!entered → edge transitions) vs tab switch (already entered → enter-* keyframes)
  const mountedEnteredRef = useRef(entered);
  const [roomsOpen, setRoomsOpen] = useState(() => window.innerWidth >= 960);
  const [inspectorOpen, setInspectorOpen] = useState(() => window.innerWidth >= 960);
  const hasToggledRoomsRef = useRef(false);
  const hasToggledInspectorRef = useRef(false);
  if (!entered) {
    mountedEnteredRef.current = false;
    hasToggledRoomsRef.current = false;
    hasToggledInspectorRef.current = false;
  }
  const tabEnter = entered && mountedEnteredRef.current;
  const [expandedAgent, setExpandedAgent] = useState<string | null>(null);

  const setRoomsOpenAnimated = (next: boolean | ((v: boolean) => boolean)) => {
    hasToggledRoomsRef.current = true;
    setRoomsOpen(next);
  };
  const setInspectorOpenAnimated = (next: boolean | ((v: boolean) => boolean)) => {
    hasToggledInspectorRef.current = true;
    setInspectorOpen(next);
  };

  useEffect(() => {
    const query = window.matchMedia('(max-width: 959px)');
    const resize = () => {
      if (query.matches) {
        setInspectorOpen(false);
        setRoomsOpen(false);
      }
    };
    query.addEventListener('change', resize);
    return () => query.removeEventListener('change', resize);
  }, []);
  const [inspectorMode, setInspectorMode] = useState<InspectorMode>('slots');
  const [bossAvatarBroken, setBossAvatarBroken] = useState(false);

  useEffect(() => {
    setBossAvatarBroken(false);
  }, [bossAvatarUrl]);
  const effectiveBossAvatarUrl = bossAvatarBroken ? bossAvatarFallbackUrl : bossAvatarUrl;

  // ── Office v2 Rooms & Workspaces ──────────────────────────────────────────
  const [workspaces, setWorkspaces] = useState<OfficeV2Workspace[]>([]);
  const [rooms, setRooms] = useState<OfficeV2Room[]>([]);
  const [activeRoomId, setActiveRoomId] = useState<string>(() => {
    try {
      const saved = window.localStorage.getItem('uc.office.activeRoomId.v2')?.trim();
      return saved || LOBBY_FALLBACK.id;
    } catch {
      return LOBBY_FALLBACK.id;
    }
  });
  useEffect(() => {
    try {
      window.localStorage.setItem('uc.office.activeRoomId.v2', activeRoomId);
    } catch {
      /* ignore storage failure */
    }
  }, [activeRoomId]);
  const [archiveMode, setArchiveMode] = useState(false);
  const [unreadByRoom, setUnreadByRoom] = useState<Record<string, number>>({});
  const [lastCursorByRoom, setLastCursorByRoom] = useState<Record<string, number>>({});
  const [sseConnected, setSseConnected] = useState(false);

  // Register workspace mini modal
  const [addWsOpen, setAddWsOpen] = useState(false);
  const [addWsName, setAddWsName] = useState('');
  const [addWsPath, setAddWsPath] = useState('');
  const [addWsBusy, setAddWsBusy] = useState(false);

  // ── Active Room Messages & Deliveries ─────────────────────────────────────
  const [roomMessages, setRoomMessages] = useState<OfficeV2Message[]>([]);
  const [roomHasMore, setRoomHasMore] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [deliveriesByMsgId, setDeliveriesByMsgId] = useState<Record<string, OfficeV2Delivery[]>>({});
  const [expandedDeliveryMsgId, setExpandedDeliveryMsgId] = useState<string | null>(null);
  const [roomMembers, setRoomMembers] = useState<OfficeV2RoomMember[]>([]);
  const [msgLoading, setMsgLoading] = useState(false);

  // ── Archive Read-Only Stream ──────────────────────────────────────────────
  const [archiveItems, setArchiveItems] = useState<Record<string, unknown>[]>([]);
  const [archiveConfigured, setArchiveConfigured] = useState(true);
  const [archiveLoading, setArchiveLoading] = useState(false);

  // ── Composer State ────────────────────────────────────────────────────────
  const [draft, setDraft] = useState('');
  const [recipients, setRecipients] = useState<string[]>([]);
  const [recipientMenuOpen, setRecipientMenuOpen] = useState(false);
  const [replyPolicy, setReplyPolicy] = useState<OfficeV2ReplyPolicy>('needed');
  const [replyToMsg, setReplyToMsg] = useState<OfficeV2Message | null>(null);
  const [pendingImages, setPendingImages] = useState<OfficeImageAttachment[]>([]);
  const [composerDragOver, setComposerDragOver] = useState(false);
  const [sending, setSending] = useState(false);
  const [sendPulse, setSendPulse] = useState(false);
  const sendingRef = useRef(false);
  const sendPulseTimerRef = useRef<number | null>(null);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const makeRequestId = () => `req_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
  const draftRequestIdRef = useRef<string>(makeRequestId());
  const roomDraftsRef = useRef(new Map<string, {
    draft: string; pendingImages: OfficeImageAttachment[]; recipients: string[];
    replyToMsg: OfficeV2Message | null; replyPolicy: OfficeV2ReplyPolicy; requestId: string;
  }>());
  const composerRoomRef = useRef<string | null>(null);
  const [membersLoadedRoom, setMembersLoadedRoom] = useState<string | null>(null);

  // ── Modals & UI Helpers ───────────────────────────────────────────────────
  const [lightboxImage, setLightboxImage] = useState<{ src: string; path: string; name: string } | null>(null);
  const [mdReader, setMdReader] = useState<{ title: string; subtitle: string; content: string; filePath?: string } | null>(null);
  const [searchQuery, setSearchQuery] = useState('');
  const [highlightMsgId, setHighlightMsgId] = useState<string | null>(null);
  const [filterMemberId, setFilterMemberId] = useState<string | null>(null);
  const [editingNickId, setEditingNickId] = useState<string | null>(null);
  const [nickDraft, setNickDraft] = useState('');
  const [handoverBusyAgent, setHandoverBusyAgent] = useState<string | null>(null);

  // ── Session Picker / Handover Modal ───────────────────────────────────────
  const [pickerSlot, setPickerSlot] = useState<SlotRow | null>(null);
  const [pickerMode, setPickerMode] = useState<'handover' | 'ext_sync'>('handover');
  const [bindWorkspaces, setBindWorkspaces] = useState<AgentWorkspaceGroup[]>([]);
  const [bindSource, setBindSource] = useState('');
  const [bindLoading, setBindLoading] = useState(false);
  const [bindError, setBindError] = useState('');
  const [bindSearch, setBindSearch] = useState('');
  const [bindExpanded, setBindExpanded] = useState<Record<string, boolean>>({});
  const [otherWsOpen, setOtherWsOpen] = useState(false);
  const [bindingSessionId, setBindingSessionId] = useState<string | null>(null);
  // Garden <-> Media sync ONLY (office sync completely removed)
  const [gardenMediaSync, setGardenMediaSync] = useState(true);
  const [syncBusy, setSyncBusy] = useState(false);
  const [extPurpose, setExtPurpose] = useState<NonOfficePurpose>('garden');
  const [extBindings, setExtBindings] = useState<Record<NonOfficePurpose, string>>({
    garden: '',
    media: '',
  });
  const bindReqIdRef = useRef(0);

  // ── Refs & Scroll ─────────────────────────────────────────────────────────
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const avatarTargetRef = useRef<string>('boss');
  const imageInputRef = useRef<HTMLInputElement | null>(null);
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const recipientWrapRef = useRef<HTMLDivElement | null>(null);
  const chatScrollRef = useRef<HTMLElement | null>(null);
  const msgRefs = useRef<Record<string, HTMLDivElement | null>>({});
  const atBottomRef = useRef(true);
  const [unreadBottomBadge, setUnreadBottomBadge] = useState(0);
  const [nearTop, setNearTop] = useState(false);

  const lightboxPresence = usePresence(lightboxImage, 175);
  const mdReaderPresence = usePresence(mdReader, 175);
  const pickerPresence = usePresence(pickerSlot, 175);
  const addWsPresence = usePresence(addWsOpen, 175);
  const [recheckingDeliveryId, setRecheckingDeliveryId] = useState<string | null>(null);

  const activeRoomIdRef = useRef(activeRoomId);
  activeRoomIdRef.current = activeRoomId;
  const archiveModeRef = useRef(archiveMode);
  archiveModeRef.current = archiveMode;

  // ── Derived Rooms List (Lobby pinned + normalized workspace rooms) ────────
  const workspaceById = useMemo(() => {
    const map = new Map<string, OfficeV2Workspace>();
    for (const ws of workspaces) map.set(ws.id, ws);
    return map;
  }, [workspaces]);

  const { lobbyRoom, workspaceRooms } = useMemo(() => {
    let lobby: OfficeV2Room | null = null;
    const seen = new Set<string>();
    const others: OfficeV2Room[] = [];
    for (const r of rooms) {
      if (r.archived) continue;
      if (isLobbyRoom(r)) {
        if (!lobby) lobby = r;
        continue;
      }
      const norm = normalizeRoomName(r.name).toLowerCase();
      if (seen.has(`${r.workspace_id}:${norm}`)) continue;
      seen.add(`${r.workspace_id}:${norm}`);
      others.push(r);
    }
    return { lobbyRoom: lobby ?? LOBBY_FALLBACK, workspaceRooms: others };
  }, [rooms]);

  const activeRoom = useMemo(() => {
    if (activeRoomId === lobbyRoom.id) return lobbyRoom;
    return workspaceRooms.find((r) => r.id === activeRoomId) ?? lobbyRoom;
  }, [activeRoomId, lobbyRoom, workspaceRooms]);

  // Keep composer drafts scoped to the actual room instead of moving unfinished
  // messages, attachments or @ mentions into another workspace.
  useLayoutEffect(() => {
    const oldRoom = composerRoomRef.current;
    if (oldRoom === activeRoom.id) return;
    if (oldRoom) {
      roomDraftsRef.current.set(oldRoom,{draft,pendingImages,recipients,replyToMsg,replyPolicy,requestId:draftRequestIdRef.current});
    }
    setExpandedAgent(null);
    composerRoomRef.current = activeRoom.id;
    const saved = roomDraftsRef.current.get(activeRoom.id);
    setDraft(saved?.draft ?? '');
    setPendingImages(saved?.pendingImages ?? []);
    setRecipients(saved?.recipients ?? []);
    setReplyToMsg(saved?.replyToMsg ?? null);
    setReplyPolicy(saved?.replyPolicy ?? 'needed');
    draftRequestIdRef.current = saved?.requestId ?? makeRequestId();
    setRecipientMenuOpen(false);
    setRoomMembers([]);
    setMembersLoadedRoom(null);
    setRoomMessages([]);
    setRoomHasMore(false);
  }, [activeRoom.id]);

  // ── Merged Slot Cards (room members + legacy member metadata) ─────────────
  const slots = useMemo<SlotRow[]>(() => {
    const legacyMap = new Map<string, OfficeMember>();
    for (const m of members) legacyMap.set(m.id, m);

    const slotMap = new Map<string, SlotRow>();
    for (const rm of roomMembers) {
      const lm = legacyMap.get(rm.agent_id) ?? null;
      const name = lm?.name ?? rm.agent_id;
      slotMap.set(rm.agent_id, {
        agentId: rm.agent_id,
        name,
        short: lm?.short ?? name.slice(0, 1),
        avatarUrl: lm?.avatarUrl,
        online: lm?.online ?? false,
        kind: rm.kind,
        activeSessionId: rm.active_session_id || '',
        handoverInProgress: rm.handover_in_progress,
        handoverToken: rm.handover_token || '',
        wakeMode: rm.wake_mode,
        legacyMember: lm,
        roomMember: rm,
      });
    }
    for (const lm of members) {
      if (slotMap.has(lm.id)) continue;
      const kind: OfficeV2MemberKind = classifyMemberById(lm.id, memberEvidence);
      slotMap.set(lm.id, {
        agentId: lm.id,
        name: lm.name,
        short: lm.short,
        avatarUrl: lm.avatarUrl,
        online: lm.online,
        kind,
        // A v1 global binding is not a v2 room slot.
        activeSessionId: '',
        handoverInProgress: false,
        handoverToken: '',
        legacyMember: lm,
        roomMember: null,
      });
    }
    return Array.from(slotMap.values());
  }, [roomMembers, members, memberEvidence]);

  const slotById = useMemo(() => {
    const map = new Map<string, SlotRow>();
    for (const s of slots) map.set(s.agentId, s);
    return map;
  }, [slots]);

  const selectedSlot = expandedAgent ? slotById.get(expandedAgent) : undefined;
  const [drawerSlot, setDrawerSlot] = useState<SlotRow | null>(null);
  useEffect(() => {
    if (selectedSlot) {
      setDrawerSlot(selectedSlot);
      return;
    }
    const timer = window.setTimeout(() => setDrawerSlot(null), 280);
    return () => window.clearTimeout(timer);
  }, [selectedSlot]);
  const activeDrawerSlot = selectedSlot ?? drawerSlot;
  const mentionable = slots.filter(slot =>
    slot.roomMember && slot.wakeMode !== 'mute' && slot.agentId.toLowerCase() !== 'boss'
  );
  const profileRef = useRef<HTMLDivElement>(null);

  useLayoutEffect(() => {
    profileRef.current?.scrollIntoView({ block: 'nearest' });
  }, [expandedAgent, inspectorMode, inspectorOpen]);

  // ── API Loaders ───────────────────────────────────────────────────────────
  // M7: directory refresh requests are guarded by a monotonically increasing
  // sequence so an older (slower) response can never overwrite a newer room list.
  const directorySeqRef = useRef(0);
  const pendingBootRoomRef = useRef<{ epoch: number; roomId: string } | null>(null);
  const loadDirectory = useCallback(async (): Promise<{ roomId: string; switched: boolean }> => {
    const seq = ++directorySeqRef.current;
    const [wsRes, roomRes] = await Promise.all([
      fetchOfficeV2Workspaces(),
      fetchOfficeV2Rooms(false),
    ]);
    const curId = activeRoomIdRef.current;
    if (seq !== directorySeqRef.current) return { roomId: curId, switched: false }; // stale response: a newer refresh already ran
    if (wsRes.ok && wsRes.data?.ok) {
      setWorkspaces(wsRes.data.workspaces ?? []);
    }
    if (roomRes.ok && roomRes.data?.ok) {
      const list = roomRes.data.rooms ?? [];
      setRooms(list);
      const foundLobby = list.find((r) => !r.archived && isLobbyRoom(r));
      const curExists = list.some((r) => !r.archived && r.id === curId);
      if (foundLobby && (curId === LOBBY_FALLBACK.id || (list.length > 0 && !curExists))) {
        const switched = foundLobby.id !== curId;
        if (switched) {
          setActiveRoomId(foundLobby.id);
        }
        return { roomId: foundLobby.id, switched };
      }
    }
    return { roomId: curId, switched: false };
  }, []);

  const loadDeliveriesForMessages = useCallback(async (msgs: OfficeV2Message[]) => {
    const targets = msgs.slice(-12).filter((m) => isBossSender(m.from_agent) || m.mentions.length > 0);
    if (targets.length === 0) return;
    const results = await Promise.all(
      targets.map(async (m) => {
        const res = await fetchOfficeV2MessageDeliveries(m.id);
        return res.ok && res.data?.ok ? { msgId: m.id, deliveries: res.data.deliveries ?? [] } : null;
      }),
    );
    setDeliveriesByMsgId((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const r of results) {
        if (!r) continue;
        const prevList = next[r.msgId] ?? [];
        const byKey = new Map<string, OfficeV2Delivery>();
        for (const d of prevList) {
          byKey.set(d.delivery_id || d.agent_id, d);
        }
        let anyUpdated = false;
        for (const d of r.deliveries) {
          const key = d.delivery_id || d.agent_id;
          const old = byKey.get(key);
          if (!old || !old.updated_at || (d.updated_at && d.updated_at >= old.updated_at)) {
            byKey.set(key, d);
            anyUpdated = true;
          }
        }
        if (anyUpdated) {
          next[r.msgId] = Array.from(byKey.values());
        }
        if (anyUpdated)
        changed = true;
      }
      return changed ? next : prev;
    });
  }, []);

  const roomReqSeqRef = useRef<Record<string, number>>({});
  const loadRoomContent = useCallback(
    async (roomId: string, opts?: { silent?: boolean }) => {
      const reqSeq = (roomReqSeqRef.current[roomId] ?? 0) + 1;
      roomReqSeqRef.current[roomId] = reqSeq;
      if (!opts?.silent) setMsgLoading(true);
      try {
        const [memRes, msgRes] = await Promise.all([
          fetchOfficeV2RoomMembers(roomId),
          fetchOfficeV2RoomMessages(roomId, { limit: 60 }),
        ]);
        if (roomId !== activeRoomIdRef.current || reqSeq !== roomReqSeqRef.current[roomId]) return;
        if (memRes.ok && memRes.data?.ok) {
          setRoomMembers(memRes.data.members ?? []);
          setMembersLoadedRoom(roomId);
        }
        if (msgRes.ok && msgRes.data?.ok) {
          const items = msgRes.data.items ?? [];
          if (opts?.silent) {
            setRoomMessages((prev) => {
              if (prev.length === 0) return items;
              const byId = new Map<string, OfficeV2Message>();
              for (const m of prev) byId.set(m.id, m);
              for (const m of items) byId.set(m.id, m);
              return Array.from(byId.values()).sort((a, b) => a.cursor - b.cursor);
            });
          } else {
            setRoomMessages(items);
          }
          if (!opts?.silent) setRoomHasMore(Boolean(msgRes.data.hasMore));
          const latest = items[items.length - 1];
          if (latest) {
            setLastCursorByRoom((prev) => ({ ...prev, [roomId]: Math.max(prev[roomId] ?? 0, latest.cursor) }));
            if (!archiveModeRef.current && atBottomRef.current) {
              setUnreadByRoom((prev) => (prev[roomId] ? { ...prev, [roomId]: 0 } : prev));
              void markOfficeV2RoomRead(roomId, {
                agent_id: 'boss',
                up_to_cursor: latest.cursor,
                msg_id: latest.id,
              });
            }
          }
          void loadDeliveriesForMessages(items);
        }
      } finally {
        if (!opts?.silent) setMsgLoading(false);
        const pending = pendingBootRoomRef.current;
        if (pending && pending.roomId === roomId) {
          pendingBootRoomRef.current = null;
          onFirstScreenReady?.(pending.epoch);
        }
      }
    },
    [loadDeliveriesForMessages, onFirstScreenReady],
  );

  const loadArchive = useCallback(async () => {
    setArchiveLoading(true);
    try {
      const res = await fetchOfficeV2ArchiveMessages({ limit: 80 });
      if (res.ok && res.data?.ok) {
        setArchiveConfigured(res.data.archiveConfigured !== false);
        setArchiveItems(res.data.items ?? []);
      }
    } finally {
      setArchiveLoading(false);
    }
  }, []);

  // Boot / splash-replay hydration: once core services are ready, pull room directory
  // and active room content first, then signal the splash progress bar.
  useEffect(() => {
    if (!bootHydrateEpoch) return;
    let cancelled = false;
    void (async () => {
      try {
        const { roomId, switched } = await loadDirectory();
        if (cancelled) return;
        if (archiveModeRef.current) {
          await loadArchive();
          if (!cancelled) onFirstScreenReady?.(bootHydrateEpoch);
          return;
        }
        if (switched) {
          pendingBootRoomRef.current = { epoch: bootHydrateEpoch, roomId };
          return;
        }
        await loadRoomContent(roomId, { silent: true });
        if (!cancelled) onFirstScreenReady?.(bootHydrateEpoch);
      } catch {
        if (!cancelled) onFirstScreenReady?.(bootHydrateEpoch);
      }
    })();
    return () => {
      cancelled = true;
      if (pendingBootRoomRef.current?.epoch === bootHydrateEpoch) {
        pendingBootRoomRef.current = null;
      }
    };
  }, [bootHydrateEpoch, loadDirectory, loadRoomContent, loadArchive, onFirstScreenReady]);

  // Initial load (fallback when mounted before bootHydrateEpoch ticks)
  useEffect(() => {
    if (bootHydrateEpoch > 0) return;
    void loadDirectory();
  }, [bootHydrateEpoch, loadDirectory]);

  // Load room content when room changes
  useEffect(() => {
    if (archiveMode) {
      void loadArchive();
      return;
    }
    setFilterMemberId(null);
    setUnreadBottomBadge(0);
    setUnreadByRoom((prev) => (prev[activeRoom.id] ? { ...prev, [activeRoom.id]: 0 } : prev));
    atBottomRef.current = true;
    void loadRoomContent(activeRoom.id);
  }, [activeRoom.id, archiveMode, loadRoomContent, loadArchive]);

  // Messages and receipts arrive separately. Keep the latest row visible only
  // while the reader is following the end of the conversation.
  useLayoutEffect(() => {
    const stream = chatScrollRef.current;
    if (stream && !archiveMode && atBottomRef.current) stream.scrollTop = stream.scrollHeight;
  }, [archiveMode, roomMessages, deliveriesByMsgId]);

  // ── SSE Subscription (short-lived ticket auth) + Polling Fallback ─────────
  useEffect(() => {
    let disposed = false;
    let unsub: (() => void) | null = null;
    const onEvent = (ev: OfficeV2Event) => {
      if (disposed) return;
      if (ev.type === 'room_updated') {
        void loadDirectory();
        return;
      }
      if (ev.type === 'member_slot_updated') {
        if (ev.room_id === activeRoomIdRef.current) {
          void fetchOfficeV2RoomMembers(ev.room_id).then((res) => {
            if (!disposed && res.ok && res.data?.ok && ev.room_id === activeRoomIdRef.current) {
              setRoomMembers(res.data.members ?? []);
              setMembersLoadedRoom(ev.room_id);
            }
          });
        }
        return;
      }
      if (ev.type === 'delivery_updated') {
        setDeliveriesByMsgId((prev) => {
          const existing = prev[ev.msg_id] ?? [];
          const idx = existing.findIndex(
            (d) => d.delivery_id === ev.delivery_id || d.agent_id === ev.agent_id,
          );
          const updated: OfficeV2Delivery = {
            msg_id: ev.msg_id,
            agent_id: ev.agent_id,
            delivery_id: ev.delivery_id,
            target_session_snapshot: idx >= 0 ? existing[idx].target_session_snapshot : '',
            driver: idx >= 0 ? existing[idx].driver : '',
            status: ev.status,
            detail: ev.detail,
            updated_at: ev.updated_at,
          };
          const nextList =
            idx >= 0
              ? existing.map((d, i) => (i === idx ? updated : d))
              : [...existing, updated];
          return { ...prev, [ev.msg_id]: nextList };
        });
        return;
      }
      if (ev.type === 'message_created') {
        if (ev.room_id === activeRoomIdRef.current && !archiveModeRef.current) {
          void loadRoomContent(ev.room_id, { silent: true });
          if (!atBottomRef.current) {
            setUnreadBottomBadge((n) => n + 1);
          }
        } else {
          setUnreadByRoom((prev) => ({
            ...prev,
            [ev.room_id]: (prev[ev.room_id] ?? 0) + 1,
          }));
        }
        return;
      }
      if (ev.type === 'lagged') {
        void loadDirectory();
        if (!archiveModeRef.current) {
          void loadRoomContent(activeRoomIdRef.current, { silent: true });
        }
      }
    };

    void (async () => {
      let ticket: string | undefined;
      try {
        const ticketRes = await fetchOfficeV2EventsTicket();
        const rawTicket = ticketRes.data?.ticket?.trim();
        if (ticketRes.ok && ticketRes.data?.ok && rawTicket) {
          ticket = rawTicket;
        }
      } catch {
        ticket = undefined;
      }
      if (disposed) return;
      let sseReconnectTimer: number | null = null;
      const reconnectSse = () => {
        if (disposed) return;
        unsub?.();
        unsub = null;
        if (sseReconnectTimer !== null) window.clearTimeout(sseReconnectTimer);
        sseReconnectTimer = window.setTimeout(() => {
          sseReconnectTimer = null;
          if (disposed) return;
          void fetchOfficeV2EventsTicket()
            .then((res) => (res.ok && res.data?.ok ? res.data.ticket?.trim() : undefined))
            .catch(() => undefined)
            .then((freshTicket) => {
              if (disposed) return;
              unsub = subscribeOfficeV2Events(onEvent, {
                ...(freshTicket ? { ticket: freshTicket } : {}),
                onOpen: () => {
                  if (!disposed) setSseConnected(true);
                },
                onError: () => {
                  if (disposed) return;
                  setSseConnected(false);
                  reconnectSse();
                },
              });
            });
        }, 3000);
      };
      unsub = subscribeOfficeV2Events(onEvent, {
        ...(ticket ? { ticket } : {}),
        onOpen: () => {
          if (!disposed) setSseConnected(true);
        },
        onError: () => {
          if (!disposed) { setSseConnected(false); reconnectSse(); }
        },
      });
    })();

    return () => {
      disposed = true;
      unsub?.();
    };
  }, [loadDirectory, loadRoomContent]);

  // Polling fallback when SSE cannot send auth headers or is disconnected
  useEffect(() => {
    const intervalMs = sseConnected ? 20000 : 4000;
    const timer = window.setInterval(() => {
      void loadDirectory();
      if (!archiveModeRef.current) {
        void loadRoomContent(activeRoomIdRef.current, { silent: true });
      }
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [sseConnected, loadDirectory, loadRoomContent]);

  // Track unread cursor increments across rooms during polling
  const lastRoomCursorRef = lastCursorByRoom;
  void lastRoomCursorRef;

  // ── Scroll Handling ───────────────────────────────────────────────────────
  const handleChatScroll = () => {
    const el = chatScrollRef.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
    atBottomRef.current = atBottom;
    setNearTop(el.scrollTop < 36 && el.scrollHeight > el.clientHeight + 8);
    if (atBottom) {
      setUnreadBottomBadge(0);
      const latest = roomMessages[roomMessages.length - 1];
      if (!archiveMode && latest) {
        setUnreadByRoom((prev) => (prev[activeRoom.id] ? { ...prev, [activeRoom.id]: 0 } : prev));
      }
    }
  };

  const scrollToBottom = (behavior: ScrollBehavior = 'smooth') => {
    const el = chatScrollRef.current;
    if (!el) return;
    el.scrollTo({ top: el.scrollHeight, behavior });
    atBottomRef.current = true;
    setUnreadBottomBadge(0);
  };

  useLayoutEffect(() => {
    const el = composerRef.current;
    if (!el) return;
    el.style.height = 'auto';
    const next = Math.min(Math.max(el.scrollHeight, 24), 180);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > 180 ? 'auto' : 'hidden';
  }, [draft, archiveMode]);

  useLayoutEffect(() => {
    const stream = chatScrollRef.current;
    if (!stream) return;
    const observer = new ResizeObserver(() => {
      if (atBottomRef.current) stream.scrollTop = stream.scrollHeight;
    });
    observer.observe(stream);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    return () => {
      if (sendPulseTimerRef.current != null) window.clearTimeout(sendPulseTimerRef.current);
    };
  }, []);

  // Close menus/modals with Escape
  useEffect(() => {
    if (!recipientMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (recipientWrapRef.current && !recipientWrapRef.current.contains(e.target as Node)) {
        setRecipientMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setRecipientMenuOpen(false);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [recipientMenuOpen]);

  const closePicker = () => {
    bindReqIdRef.current++;
    setPickerSlot(null);
    setBindWorkspaces([]);
    setBindSource('');
    setBindError('');
    setBindSearch('');
    setBindExpanded({});
    setOtherWsOpen(false);
    setBindingSessionId(null);
    setBindLoading(false);
  };

  const anyModalOpen = Boolean(pickerSlot || mdReader || lightboxImage || addWsOpen);
  useEffect(() => {
    if (!anyModalOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      if (pickerSlot) closePicker();
      else if (addWsOpen) setAddWsOpen(false);
      else if (mdReader) setMdReader(null);
      else if (lightboxImage) setLightboxImage(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [anyModalOpen, pickerSlot, addWsOpen, mdReader, lightboxImage]);

  // ── Load Workspaces / External Bindings for Picker ────────────────────────
  const loadMemberWorkspaces = async (agentId: string, currentSessionId: string) => {
    const reqId = ++bindReqIdRef.current;
    setBindLoading(true);
    setBindError('');
    try {
      const res = await fetchAgentWorkspaces(agentId);
      if (reqId !== bindReqIdRef.current) return;
      if (!res.ok) {
        setBindError(res.error || '读取失败');
        setBindWorkspaces([]);
        setBindSource('');
        return;
      }
      setBindWorkspaces(res.workspaces);
      setBindSource(res.source || '');
      const initExpanded: Record<string, boolean> = {};
      res.workspaces.forEach((ws, idx) => {
        const wsKey = ws.path || ws.name;
        const hasBound = Boolean(currentSessionId && ws.sessions.some((s) => s.sessionId === currentSessionId));
        if (idx === 0 || hasBound) initExpanded[wsKey] = true;
      });
      setBindExpanded(initExpanded);
    } catch {
      if (reqId !== bindReqIdRef.current) return;
      setBindError('读取失败');
      setBindWorkspaces([]);
      setBindSource('');
    } finally {
      if (reqId === bindReqIdRef.current) setBindLoading(false);
    }
  };

  const loadExtBindings = async (agentId: string) => {
    const res = await fetchBindingsState();
    if (!res.ok) return;
    setGardenMediaSync(res.syncPurposes[agentId] !== false);
    const next: Record<NonOfficePurpose, string> = { garden: '', media: '' };
    for (const b of res.bindings) {
      if (b.agentId === agentId && (b.purpose === 'garden' || b.purpose === 'media')) {
        next[b.purpose] = b.sessionId || '';
      }
    }
    setExtBindings(next);
  };

  const openSlotPicker = (slot: SlotRow, mode: 'handover' | 'ext_sync' = 'handover') => {
    setPickerSlot(slot);
    setPickerMode(mode);
    setBindSearch('');
    setOtherWsOpen(false);
    setExtPurpose('garden');
    void loadMemberWorkspaces(slot.agentId, slot.activeSessionId);
    if (mode === 'ext_sync') {
      void loadExtBindings(slot.agentId);
    }
  };

  const { filteredBindWorkspaces, otherBindWorkspaces } = useMemo(() => {
    const q = bindSearch.trim().toLowerCase();
    const workspace = workspaceById.get(activeRoom.workspace_id);
    const restrict = pickerMode === 'handover' && !isLobbyRoom(activeRoom);

    const filterBySearch = (list: AgentWorkspaceGroup[]) => {
      if (!q) return list;
      return list
        .map((ws) => {
          const wsMatch = ws.name.toLowerCase().includes(q) || ws.path.toLowerCase().includes(q);
          const sessions = wsMatch
            ? ws.sessions
            : ws.sessions.filter(
                (s) => s.title.toLowerCase().includes(q) || s.sessionId.toLowerCase().includes(q),
              );
          return { ...ws, sessions, _wsMatch: wsMatch };
        })
        .filter((ws) => ws._wsMatch || ws.sessions.length > 0)
        .map(({ _wsMatch: _, ...rest }) => rest);
    };

    if (restrict && workspace) {
      const targetKey = workspacePathKey(workspace.path);
      const matched = bindWorkspaces.filter(
        (ws) => !ws.path.trim() || workspacePathKey(ws.path) === targetKey,
      );
      const others = bindWorkspaces.filter(
        (ws) => ws.path.trim() && workspacePathKey(ws.path) !== targetKey,
      );
      const primary =
        matched.length > 0
          ? matched
          : [
              {
                path: workspace.path,
                name: normalizeRoomName(activeRoom.name) || workspace.name,
                updatedAt: 0,
                sessions: [],
              },
            ];
      return {
        filteredBindWorkspaces: filterBySearch(primary),
        otherBindWorkspaces: filterBySearch(others),
      };
    }

    return {
      filteredBindWorkspaces: filterBySearch(bindWorkspaces),
      otherBindWorkspaces: [] as AgentWorkspaceGroup[],
    };
  }, [activeRoom, workspaceById, pickerMode, bindSearch, bindWorkspaces]);

  // ── Room / Workspace Actions ──────────────────────────────────────────────
  const handleRegisterWorkspace = async () => {
    const path = addWsPath.trim();
    if (!path || addWsBusy) return;
    setAddWsBusy(true);
    try {
      const res = await registerOfficeV2Workspace({
        path,
        ...(addWsName.trim() ? { name: addWsName.trim() } : {}),
      });
      if (!res.ok || !res.data?.ok) {
        onNotify(res.error || '添加工作区失败');
        return;
      }
      setAddWsOpen(false);
      setAddWsName('');
      setAddWsPath('');
      await loadDirectory();
      if (res.data.room?.id) {
        setArchiveMode(false);
        setActiveRoomId(res.data.room.id);
      }
      onNotify(`已添加 ${normalizeRoomName(res.data.room?.name || path)}`);
    } finally {
      setAddWsBusy(false);
    }
  };

  const handleArchiveRoom = async (room: OfficeV2Room) => {
    const res = await archiveOfficeV2Room(room.id);
    if (res.status === 403 || res.data?.code === 'OFFICE_LOBBY_PROTECTED') {
      onNotify('大厅无法归档');
      return;
    }
    if (!res.ok) {
      onNotify(res.data?.message || res.error || '归档失败');
      return;
    }
    onNotify(`已归档 ${normalizeRoomName(room.name)}`);
    // M7: only fall back to the lobby when the *currently active* room (at response
    // time, not request time) is the archived one. If the user switched to room B
    // while archiving A was in flight, B must stay selected and localStorage untouched.
    if (activeRoomIdRef.current === room.id) {
      setActiveRoomId(lobbyRoom.id);
    }
    await loadDirectory();
  };

  const handleJoinSlot = async (slot: SlotRow) => {
    if (slot.roomMember || membersLoadedRoom !== activeRoom.id) return;
    const id = activeRoom.id;
    const res = await upsertOfficeV2RoomMember(id,{agent_id:slot.agentId,kind:slot.kind,wake_mode:'auto'});
    if (!res.ok || !res.data?.ok) {onNotify(res.error || '添加成员失败');return;}
    onNotify(`已添加 ${slot.name}`);
    if (activeRoomIdRef.current===id) await loadRoomContent(id,{silent:true});
  };

  const handleRoomWake = async (slot: SlotRow) => {
    if (archiveMode || sendingRef.current || !mentionable.includes(slot)) return;
    if (slot.kind === 'local' && !slot.activeSessionId) return;
    sendingRef.current=true;
    const id=activeRoom.id;
    try {
      const res=await sendOfficeV2RoomMessage(id,{
        from_agent:'boss',body:'请查看当前群聊的未读消息。',mentions:[slot.agentId],reply_policy:'none',request_id:makeRequestId(),
      });
      if (!res.ok || !res.data?.ok) {
        onNotify(res.error || '发送失败');
      } else {
        const receipt = res.data.deliveries?.find(d => d.agent_id === slot.agentId);
        onNotify(receipt ? DELIVERY_BUCKET_META[mapDeliveryBucket(receipt.status)].label : '消息已发送，未生成唤醒请求');
      }
      if (activeRoomIdRef.current===id) await loadRoomContent(id,{silent:true});
    } finally {sendingRef.current=false;}
  };

  const handleRemoveSlot = async (slot: SlotRow) => {
    const res = await removeOfficeV2RoomMember(activeRoom.id, slot.agentId);
    if (!res.ok) {
      onNotify(res.data?.message || res.error || '移除失败');
      return;
    }
    onNotify(`已移除 ${slot.name}`);
    await loadRoomContent(activeRoom.id, { silent: true });
  };

  // ── Session Handover CAS Actions ──────────────────────────────────────────
  const handleHandoverSelect = async (slot: SlotRow, newSessionId: string, workspacePath = '') => {
    if (!newSessionId || bindingSessionId || slot.kind !== 'local') return;
    // M6: never act on a stale slot snapshot. Require the active room's member
    // list to have finished loading, and re-read the latest slot from the server
    // right before submitting so the CAS guard and "already in room" decision are
    // based on current state (a muted existing member must keep its wake_mode).
    const roomId = activeRoom.id;
    if (membersLoadedRoom !== roomId) {
      onNotify('成员列表尚未加载完成，请稍后重试');
      return;
    }
    setBindingSessionId(newSessionId);
    try {
      const latestRes = await fetchOfficeV2RoomMembers(roomId);
      if (roomId !== activeRoomIdRef.current) return; // user switched room while loading
      const latestMembers = latestRes.ok && latestRes.data?.ok ? (latestRes.data.members ?? []) : null;
      if (latestMembers) {
        setRoomMembers(latestMembers);
        setMembersLoadedRoom(roomId);
      }
      const latest = latestMembers?.find((m) => m.agent_id === slot.agentId) ?? null;
      const expectedOldSession = latest ? (latest.active_session_id || '') : '';
      // Atomic server operation: join-if-absent + CAS bind. If the local real session
      // is not yet registered in control store, verify its local host/workspace origin,
      // register it once, and retry with the exact same expectedOldSession.
      const result = await bindLocalOfficeSessionWithRecovery({
        roomId,
        agentId: slot.agentId,
        expectedOldSession,
        candidate: {
          agentId: slot.agentId,
          sessionId: newSessionId,
          workspacePath,
          source: bindSource,
        },
        isStillActiveRoom: () => roomId === activeRoomIdRef.current,
        bindMember: (payload) => bindOfficeV2RoomMember(roomId, slot.agentId, payload),
        registerSession: (payload) => registerControlSession(payload),
      });
      if (!result.ok) {
        if (!result.aborted) {
          onNotify(result.message || '绑定失败，已保留原设置');
          // Conflict/race: refresh the real slot state so the UI does not keep a stale snapshot.
          if (roomId === activeRoomIdRef.current) await loadRoomContent(roomId, { silent: true });
        }
        return;
      }
      onNotify(result.recovered ? `已补登记并切换 ${slot.name} 的会话` : `已切换 ${slot.name} 的会话`);
      closePicker();
      if (roomId === activeRoomIdRef.current) await loadRoomContent(roomId, { silent: true });
    } finally {
      setBindingSessionId(null);
    }
  };

  const handleHandoverCancel = async (slot: SlotRow) => {
    if (handoverBusyAgent) return;
    setHandoverBusyAgent(slot.agentId);
    try {
      const res = await officeV2RoomHandover(activeRoom.id, {
        action: 'cancel',
        agent_id: slot.agentId,
        expected_old_session: slot.activeSessionId ?? '',
        token: slot.handoverToken || undefined,
      });
      if (!res.ok || !res.data?.ok) {
        onNotify(res.error || '取消失败');
        return;
      }
      onNotify(`已取消 ${slot.name} 的会话交接`);
      await loadRoomContent(activeRoom.id, { silent: true });
    } finally {
      setHandoverBusyAgent(null);
    }
  };

  const handleHandoverRecover = async (slot: SlotRow) => {
    if (handoverBusyAgent) return;
    setHandoverBusyAgent(slot.agentId);
    try {
      const res = await officeV2RoomHandover(activeRoom.id, {
        action: 'recover',
        agent_id: slot.agentId,
      });
      if (!res.ok || !res.data?.ok) {
        onNotify(res.error || '恢复失败');
        return;
      }
      onNotify(res.data.recovered ? `已恢复 ${slot.name}` : '无需恢复');
      await loadRoomContent(activeRoom.id, { silent: true });
    } finally {
      setHandoverBusyAgent(null);
    }
  };

  // ── Image & Avatar Helpers ────────────────────────────────────────────────
  function openAvatarPicker(target: string) {
    avatarTargetRef.current = target;
    avatarInputRef.current?.click();
  }

  async function handleAvatarFileSelected(files: FileList | null) {
    const file = files?.[0];
    if (!file) return;
    try {
      const pngDataUrl = await cropFileToAvatarPng(file, 160);
      onUpdateMemberAvatar(avatarTargetRef.current, pngDataUrl);
    } catch {
      onNotify('读取头像失败');
    }
  }

  async function addImageFiles(files: File[]) {
    const imageFiles = files.filter((f) => f.type.startsWith('image/'));
    if (imageFiles.length === 0) return;
    const savedList: OfficeImageAttachment[] = [];
    for (const file of imageFiles) {
      try {
        const dataUrl = await fileToDataUrl(file);
        const saved = await saveOfficeImage(dataUrl, file.name || `paste-${Date.now()}.png`);
        savedList.push(saved);
      } catch {
        onNotify(`保存失败 ${file.name}`);
      }
    }
    if (savedList.length > 0) {
      setPendingImages((prev) => [...prev, ...savedList]);
    }
  }

  function handleComposerPaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    if (archiveMode) return;
    const items = Array.from(e.clipboardData?.items ?? []);
    const imgFiles = items
      .filter((it) => it.kind === 'file' && it.type.startsWith('image/'))
      .map((it) => it.getAsFile())
      .filter((f): f is File => Boolean(f));
    if (imgFiles.length > 0) {
      e.preventDefault();
      void addImageFiles(imgFiles);
    }
  }

  function handleComposerDrop(e: DragEvent<HTMLDivElement>) {
    e.preventDefault();
    setComposerDragOver(false);
    if (archiveMode) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length > 0) void addImageFiles(files);
  }

  // ── Mention Selector & Send (default NO wake + stable request_id) ─────────
  useEffect(() => {
    if (!sendingRef.current && !draft.trim() && pendingImages.length === 0) {
      draftRequestIdRef.current = makeRequestId();
    }
  }, [draft, pendingImages.length]);

  const recipientLabel = useMemo(() => {
    if (recipients.length === 0) return '@ 提及成员';
    if (recipients.includes('all')) return '@全体成员';
    return `@${recipients
      .map((id) => slotById.get(id)?.name ?? id)
      .join('、')}`;
  }, [recipients, slotById]);

  function toggleRecipient(id: string) {
    if (id === 'all') {
      setRecipients((prev) => (prev.includes('all') ? [] : ['all']));
      return;
    }
    setRecipients((prev) => {
      const cleaned = prev.filter((x) => x !== 'all');
      if (cleaned.includes(id)) {
        return cleaned.filter((x) => x !== id);
      }
      return [...cleaned, id];
    });
  }

  async function handleSend() {
    if (archiveMode || sendingRef.current || membersLoadedRoom !== activeRoom.id) return;
    const roomId=activeRoom.id;
    if (replyToMsg && replyToMsg.room_id!==roomId) {onNotify('回复目标不在当前群');return;}
    if (recipients.some(id => id === 'all' ? !mentionable.length : !mentionable.some(slot => slot.agentId === id))) {
      onNotify('提及对象已不可用，请重新选择');
      return;
    }
    const body = draft.trim();
    if (!body && pendingImages.length === 0) return;

    const requestId = draftRequestIdRef.current;
    const snapshot = { draft, pendingImages, replyToMsg, replyPolicy, recipients };
    const mentions = recipients.includes('all') ? ['all'] : [...recipients];
    const attachments = pendingImages.map((img) => ({
      path: img.path,
      name: img.name,
      ...(img.dataUrl ? { dataUrl: img.dataUrl } : {}),
    }));

    sendingRef.current = true;
    setSending(true);
    setDraft('');
    setPendingImages([]);
    setReplyToMsg(null);
    setRecipients([]);
    setReplyPolicy('needed');
    setRecipientMenuOpen(false);
    setSendPulse(true);
    if (sendPulseTimerRef.current != null) window.clearTimeout(sendPulseTimerRef.current);
    sendPulseTimerRef.current = window.setTimeout(() => setSendPulse(false), 320);

    try {
      const res = await sendOfficeV2RoomMessage(roomId, {
        from_agent: 'boss',
        body: body || '[图片]',
        mentions,
        reply_policy: recipients.length ? replyPolicy : 'none',
        request_id: requestId,
        ...(snapshot.replyToMsg ? { reply_to: snapshot.replyToMsg.id } : {}),
        ...(attachments.length > 0 ? { attachments } : {}),
      });
      if (!res.ok || !res.data?.ok) {
        if (activeRoomIdRef.current!==roomId) {
          roomDraftsRef.current.set(roomId,{...snapshot,requestId});
        } else if (!draftRef.current.trim()) {
          setDraft(snapshot.draft);
          setPendingImages(snapshot.pendingImages);
          setReplyToMsg(snapshot.replyToMsg);
          setReplyPolicy(snapshot.replyPolicy);
          setRecipients(snapshot.recipients);
        }
        onNotify(res.error || '发送失败');
        return;
      }
      if (activeRoomIdRef.current !== roomId) {
        const saved = roomDraftsRef.current.get(roomId);
        if (saved?.requestId === requestId) saved.requestId = makeRequestId();
        return;
      }
      draftRequestIdRef.current = makeRequestId();
      const created = res.data.message;
      const deliveries = res.data.deliveries ?? [];
      setRoomMessages((prev) => (prev.some((m) => m.id === created.id) ? prev : [...prev, created]));
      setDeliveriesByMsgId((prev) => ({ ...prev, [created.id]: deliveries }));
      window.requestAnimationFrame(() => scrollToBottom('smooth'));
    } finally {
      sendingRef.current = false;
      setSending(false);
    }
  }

  const handleLoadOlder = async () => {
    if (loadingOlder || !roomHasMore || roomMessages.length === 0) return;
    const firstCursor = roomMessages[0].cursor;
    const el = chatScrollRef.current;
    const prevHeight = el?.scrollHeight ?? 0;
    setLoadingOlder(true);
    try {
      const res = await fetchOfficeV2RoomMessages(activeRoom.id, {
        before_cursor: firstCursor,
        limit: 40,
      });
      if (activeRoomIdRef.current !== activeRoom.id || archiveModeRef.current) return;
      if (res.ok && res.data?.ok) {
        const older = res.data.items ?? [];
        setRoomHasMore(Boolean(res.data.hasMore));
        if (older.length > 0) {
          setRoomMessages((prev) => {
            const existingIds = new Set(prev.map((m) => m.id));
            return [...older.filter((m) => !existingIds.has(m.id)), ...prev];
          });
          window.requestAnimationFrame(() => {
            const cur = chatScrollRef.current;
            if (cur && activeRoomIdRef.current === activeRoom.id && !archiveModeRef.current) cur.scrollTop += Math.max(0, cur.scrollHeight - prevHeight);
          });
        }
      }
    } finally {
      setLoadingOlder(false);
    }
  };

  // ── Filtering & Search ────────────────────────────────────────────────────
  const visibleMessages = useMemo(() => {
    if (!filterMemberId) return roomMessages;
    return roomMessages.filter((m) => m.from_agent === filterMemberId);
  }, [roomMessages, filterMemberId]);

  const parsedArchive = useMemo(
    () => archiveItems.map((it, idx) => extractArchiveFields(it, idx)),
    [archiveItems],
  );

  const searchHits = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (archiveMode) {
      const pool = q
        ? parsedArchive.filter((m) => m.body.toLowerCase().includes(q) || m.fromName.toLowerCase().includes(q))
        : parsedArchive.slice(-12);
      return pool.slice(-24).reverse().map((m) => ({
        id: m.id,
        sender: m.fromName,
        time: m.time,
        text: m.body,
      }));
    }
    const pool = q
      ? roomMessages.filter((m) => {
          const sender = isBossSender(m.from_agent) ? bossName : (slotById.get(m.from_agent)?.name ?? m.from_agent);
          return m.body.toLowerCase().includes(q) || sender.toLowerCase().includes(q);
        })
      : roomMessages.slice(-12);
    return pool.slice(-24).reverse().map((m) => ({
      id: m.id,
      sender: isBossSender(m.from_agent) ? bossName : (slotById.get(m.from_agent)?.name ?? m.from_agent),
      time: formatClockTime(m.created_at),
      text: m.body,
    }));
  }, [archiveMode, parsedArchive, roomMessages, searchQuery, slotById, bossName]);

  function jumpToMessage(msgId: string) {
    if (!archiveMode && filterMemberId && !msgRefs.current[msgId]) {
      setFilterMemberId(null);
      window.requestAnimationFrame(() => scrollToMessage(msgId));
      return;
    }
    scrollToMessage(msgId);
  }

  function scrollToMessage(msgId: string) {
    const el = msgRefs.current[msgId];
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightMsgId(msgId);
      window.setTimeout(() => setHighlightMsgId((cur) => (cur === msgId ? null : cur)), 1600);
    }
  }

  // ── Render ────────────────────────────────────────────────────────────────

  const showContextPill = archiveMode || !isLobbyRoom(activeRoom) || Boolean(filterMemberId);
  const contextPillPresence = usePresence(showContextPill, 180);
  const pillAnimateOnMountRef = useRef(entered);
  if (!entered) {
    pillAnimateOnMountRef.current = false;
  } else if (!contextPillPresence.present) {
    pillAnimateOnMountRef.current = true;
  }
  const recipientMenuPresence = usePresence(recipientMenuOpen, 150);
  const jumpBadgePresence = usePresence(unreadBottomBadge > 0 ? unreadBottomBadge : null, 160);
  const membersCardPresence = usePresence(inspectorOpen, 175);
  const membersPillPresence = usePresence(!inspectorOpen, 155);
  const roomsCardPresence = usePresence(roomsOpen, 175);
  const roomsPillPresence = usePresence(!roomsOpen, 155);
  const [renderedReplyTo, setRenderedReplyTo] = useState<OfficeV2Message | null>(null);
  useEffect(() => {
    if (replyToMsg) {
      setRenderedReplyTo(replyToMsg);
      return;
    }
    const timer = window.setTimeout(() => setRenderedReplyTo(null), 280);
    return () => window.clearTimeout(timer);
  }, [replyToMsg]);
  const bothDockCollapsed = !inspectorOpen && !roomsOpen;

  return (
    <div style={{ position: 'fixed', inset: 0, zIndex: 'var(--z-page)', pointerEvents: 'none' }}>
      {/* Dead-Center Optical Conversation Stage (no full-width top bar!) */}
      <div
        className={`office-stage${navCollapsed ? ' is-nav-collapsed' : ''}${bothDockCollapsed ? ' is-dock-collapsed' : ''}`}
      >
        <div className="office-thread-shell">
          {contextPillPresence.present && (
            <div className="office-context-pill-wrap">
              <div
                className={`glass-island office-context-pill office-edge-top${pillAnimateOnMountRef.current ? ' enter-top' : ''}`}
                data-closing={contextPillPresence.closing || undefined}
              >
                {archiveMode ? <History size={14} color="var(--accent-blue)" /> : <Hash size={14} color="var(--accent-blue)" />}
                <strong>{archiveMode ? '旧版消息' : normalizeRoomName(activeRoom.name)}</strong>
                {archiveMode ? (
                  <span className="office-badge-readonly">只读</span>
                ) : (
                  <span
                    className={`status-dot ${sseConnected ? 'online' : ''}`}
                    title={sseConnected ? '实时连接' : '定时刷新'}
                  />
                )}
                {filterMemberId && !archiveMode && (
                  <button
                    type="button"
                    className="office-filter-chip"
                    onClick={() => setFilterMemberId(null)}
                  >
                    <span>{slotById.get(filterMemberId)?.name ?? filterMemberId}</span>
                    <X size={11} />
                  </button>
                )}
                <button
                  type="button"
                  className="icon-btn"
                  style={{ width: 22, height: 22 }}
                  title="刷新"
                  onClick={() => {
                    if (archiveMode) void loadArchive();
                    else {
                      void loadDirectory();
                      void loadRoomContent(activeRoom.id, { silent: true });
                    }
                  }}
                >
                  <RefreshCw size={12} className={msgLoading || archiveLoading ? 'uc-spin' : undefined} />
                </button>
              </div>
            </div>
          )}

          <main
            key={archiveMode ? 'stream-archive' : `stream-${activeRoom.id}`}
            ref={chatScrollRef}
            onScroll={handleChatScroll}
            className={`office-stream chat-scroll-hidden edge-fade${showContextPill ? ' has-context-pill' : ''}${tabEnter && (archiveMode ? parsedArchive.length > 0 : visibleMessages.length > 0) ? ' enter-pop' : entered ? ' office-stream-swap' : ''}`}
          >
            {(archiveMode || visibleMessages.length > 0) && <div style={{ marginTop: 'auto' }} />}

            {!archiveMode && roomHasMore && (
              <div className="office-load-older" style={{ opacity: nearTop || loadingOlder ? 1 : 0.72 }}>
                <button
                  type="button"
                  className="glass-island-strong"
                  disabled={loadingOlder}
                  onClick={() => void handleLoadOlder()}
                >
                  {loadingOlder ? <Loader2 size={12} className="uc-spin" /> : <ArrowUp size={12} />}
                  <span>加载更早消息</span>
                </button>
              </div>
            )}

            {archiveMode ? (
              parsedArchive.length === 0 ? (
                <div className="office-empty">
                  {archiveLoading ? <Loader2 size={20} className="uc-spin" /> : <History size={22} />}
                  <span>{archiveLoading ? '加载中…' : archiveConfigured ? '暂无记录' : '未配置旧版存档'}</span>
                </div>
              ) : (
                parsedArchive.map((m) => {
                  const mine = isBossSender(m.fromAgent);
                  const highlighted = highlightMsgId === m.id;
                  const slot = slotById.get(m.fromAgent);
                  const displayName = mine ? bossName : (slot?.name ?? m.fromName);
                  const avatarUrl = mine ? effectiveBossAvatarUrl : slot?.avatarUrl;
                  const avatarChar = displayName.slice(0, 1) || '?';
                  return (
                    <div
                      key={m.id}
                      ref={(el) => {
                        msgRefs.current[m.id] = el;
                      }}
                      className="office-message bubble-row"
                      data-mine={mine}
                      data-highlighted={highlighted}
                    >
                      <div className="office-msg-avatar">
                        {avatarUrl ? <img src={avatarUrl} alt={displayName} /> : avatarChar}
                      </div>
                      <div className="office-message-main">
                        <div className="office-meta">
                          <strong className="office-author">{displayName}</strong>
                          <span className="office-clock mono">{m.time}</span>
                          <span className="office-badge-readonly">只读</span>
                        </div>
                        <div className="office-body bubble-card bubble-selectable">
                          {m.body && <div>{m.body}</div>}
                          {m.images.length > 0 && (
                            <div className={`office-bubble-images${m.body ? ' has-text' : ''}`}>
                              {m.images.map((img, i) => (
                                <BubbleImageItem
                                  key={`${img.path}-${i}`}
                                  img={img}
                                  onPreview={(src, path, name) => setLightboxImage({ src, path, name })}
                                />
                              ))}
                            </div>
                          )}
                        </div>
                      </div>
                    </div>
                  );
                })
              )
            ) : visibleMessages.length === 0 ? (
              <div className="office-empty">
                {msgLoading ? <Loader2 size={20} className="uc-spin" /> : <MessageSquare size={22} />}
                <span>{msgLoading ? '加载中…' : filterMemberId ? '该成员暂无消息' : '暂无消息'}</span>
              </div>
            ) : (
              visibleMessages.map((m) => {
                const mine = isBossSender(m.from_agent);
                const highlighted = highlightMsgId === m.id;
                const slot = slotById.get(m.from_agent);
                const displayName = mine ? bossName : (slot?.name ?? m.from_agent);
                const avatarUrl = mine ? effectiveBossAvatarUrl : slot?.avatarUrl;
                const avatarChar = slot?.short ?? (displayName.slice(0, 1) || '?');
                const canChangeAvatar = mine ? !bossAvatarFromGitHub : Boolean(slot?.legacyMember);
                const images = extractImageAttachments(m.attachments);
                const targetLabels = m.mentions?.some((id) => id === 'all' || id === '@all')
                  ? ['全员']
                  : (m.mentions ?? [])
                      .filter((t) => t && t !== 'all' && t !== '@all')
                      .map((id) => (isBossSender(id) ? bossName : (slotById.get(id)?.name ?? id)));
                const msgDeliveries = deliveriesByMsgId[m.id] ?? [];
                const showDeliveryCapsule = msgDeliveries.length > 0;
                const bucket = summarizeDeliveries(msgDeliveries);
                const bucketMeta = DELIVERY_BUCKET_META[bucket];
                const policyTag = m.reply_policy === 'on_done' ? '完成后回复' : REPLY_POLICY_OPTIONS.find((p) => p.value === m.reply_policy)?.label;
                const deliveryExpanded = expandedDeliveryMsgId === m.id;

                return (
                  <div
                    key={m.id}
                    ref={(el) => {
                      msgRefs.current[m.id] = el;
                    }}
                    className="office-message bubble-row"
                    data-mine={mine}
                    data-highlighted={highlighted}
                  >
                    <button
                      type="button"
                      className="office-msg-avatar"
                      style={{ cursor: canChangeAvatar ? 'pointer' : 'default' }}
                      onClick={() => {
                        if (mine) {
                          if (!bossAvatarFromGitHub) openAvatarPicker('boss');
                        } else if (slot?.legacyMember) {
                          openAvatarPicker(slot.agentId);
                        }
                      }}
                      title={displayName}
                    >
                      <span aria-hidden={Boolean(avatarUrl)}>{avatarChar}</span>
                      {avatarUrl && (
                        <img
                          src={avatarUrl}
                          alt={displayName}
                          onError={() => {
                            if (mine && bossAvatarFromGitHub && !bossAvatarBroken) setBossAvatarBroken(true);
                          }}
                        />
                      )}
                    </button>

                    <div className="office-message-main">
                      <div className="office-meta">
                        <strong className="office-author">{displayName}</strong>
                        {targetLabels.map((name, ti) => (
                          <span key={ti} className="office-tag">@{name}</span>
                        ))}
                        {policyTag && targetLabels.length > 0 && (
                          <span className="office-policy-tag">{policyTag}</span>
                        )}
                        <span className="office-clock">{formatClockTime(m.created_at)}</span>
                        {showDeliveryCapsule && (
                          <button
                            type="button"
                            className="office-receipt"
                            aria-expanded={deliveryExpanded}
                            style={{ color: bucketMeta.color }}
                            onClick={() => setExpandedDeliveryMsgId(deliveryExpanded ? null : m.id)}
                          >
                            {bucketMeta.label}
                            <ChevronDown size={11} />
                          </button>
                        )}
                        <span className="office-message-actions">
                          <button
                            type="button"
                            className="icon-btn"
                            title="引用回复"
                            onClick={() => {
                              setReplyToMsg(m);
                              setRecipients(
                                !mine && mentionable.some((s) => s.agentId === m.from_agent) ? [m.from_agent] : [],
                              );
                              window.requestAnimationFrame(() => composerRef.current?.focus());
                            }}
                          >
                            <CornerUpLeft size={13} />
                          </button>
                          <button
                            type="button"
                            className="icon-btn"
                            title="复制"
                            onClick={async () => {
                              try {
                                await copyText(m.body);
                                onNotify('已复制');
                              } catch {
                                onNotify('复制失败');
                              }
                            }}
                          >
                            <Copy size={13} />
                          </button>
                        </span>
                      </div>

                      {msgDeliveries.length > 0 && (
                        <div className="accordion-grid" data-open={deliveryExpanded}>
                          <div className="accordion-inner">
                            <div className="office-receipt-pills">
                              {msgDeliveries.map((d) => {
                                const dBucket = mapDeliveryBucket(d.status);
                                const b = DELIVERY_BUCKET_META[dBucket];
                                const canRecheck =
                                  dBucket === 'in_flight' ||
                                  (d.status === 'unknown' &&
                                    d.driver === 'plugin-http' &&
                                    d.target_session_snapshot &&
                                    /^http-timeout:\s*\S/.test(d.detail));
                                const busyRecheck = recheckingDeliveryId === d.delivery_id;
                                return canRecheck ? (
                                  <button
                                    key={`${d.agent_id}-${d.delivery_id}`}
                                    type="button"
                                    className="office-receipt-pill"
                                    disabled={busyRecheck}
                                    title="刷新送达状态"
                                    onClick={async () => {
                                      setRecheckingDeliveryId(d.delivery_id);
                                      try {
                                        const r = await recheckOfficeV2Delivery(d.delivery_id);
                                        const updated = r.data?.delivery;
                                        if (r.ok && updated) {
                                          setDeliveriesByMsgId((prev) => ({
                                            ...prev,
                                            [m.id]: (prev[m.id] ?? []).map((item) =>
                                              item.delivery_id === updated.delivery_id ? updated : item,
                                            ),
                                          }));
                                        }
                                      } finally {
                                        setRecheckingDeliveryId((cur) => (cur === d.delivery_id ? null : cur));
                                      }
                                    }}
                                    style={{
                                      color: b.color,
                                      background: b.bg,
                                      border: `1px solid ${b.border}`,
                                      cursor: busyRecheck ? 'default' : 'pointer',
                                    }}
                                  >
                                    <span>{slotById.get(d.agent_id)?.name ?? d.agent_id} · {b.label}</span>
                                    <RefreshCw size={9} className={busyRecheck ? 'uc-spin' : undefined} />
                                  </button>
                                ) : (
                                  <span
                                    key={`${d.agent_id}-${d.delivery_id}`}
                                    className="office-receipt-pill"
                                    style={{
                                      color: b.color,
                                      background: b.bg,
                                      border: `1px solid ${b.border}`,
                                    }}
                                  >
                                    {slotById.get(d.agent_id)?.name ?? d.agent_id} · {b.label}
                                  </span>
                                );
                              })}
                            </div>
                          </div>
                        </div>
                      )}

                      <div className="office-body bubble-card">
                        {(() => {
                          const clean = m.body.replace(/\n?\[附件MD:\s*[^\]]+\]/g, '').trim();
                          const { shortText, overflowMd, effectiveCount } = splitBubbleText(clean, 60);
                          const attachedMd = extractAttachedMdPath(m.body);
                          const mdRefs = extractMdFileRefs(m.body);
                          return (
                            <>
                              {shortText && <div className="bubble-selectable">{shortText}</div>}
                              {images.length > 0 && (
                                <div className={`office-bubble-images${shortText ? ' has-text' : ''}`}>
                                  {images.map((img, i) => (
                                    <BubbleImageItem
                                      key={`${img.path}-${i}`}
                                      img={img}
                                      onPreview={(src, path, name) => setLightboxImage({ src, path, name })}
                                    />
                                  ))}
                                </div>
                              )}
                              {(overflowMd || attachedMd || mdRefs.length > 0) && (
                                <div className="office-md-stack">
                                  {(overflowMd || attachedMd) && (
                                    <button
                                      type="button"
                                      className="composer-chip office-md-card"
                                      onClick={async () => {
                                        let filePath = attachedMd?.path;
                                        let content = clean;
                                        if (filePath) {
                                          const disk = await readOfficeMd(filePath);
                                          if (disk) content = disk;
                                        } else {
                                          const persisted = await saveOfficeMd(`msg-${m.id.slice(-8)}.md`, clean);
                                          if (persisted) filePath = persisted.path;
                                        }
                                        setMdReader({
                                          title: attachedMd?.name || `msg-${m.id.slice(-8)}.md`,
                                          subtitle: `${displayName} · ${formatClockTime(m.created_at)} · ${effectiveCount} 字`,
                                          content,
                                          filePath,
                                        });
                                      }}
                                    >
                                      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                                        <FileText size={12} color="var(--accent-blue)" />
                                        <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                          {attachedMd?.name || `msg-${m.id.slice(-8)}.md`}
                                        </span>
                                      </span>
                                      <span className="mono" style={{ fontSize: 10.5, color: 'var(--accent-blue)' }}>
                                        {effectiveCount}字
                                      </span>
                                    </button>
                                  )}
                                  {mdRefs.map((ref) => (
                                    <button
                                      type="button"
                                      key={ref.path}
                                      className="composer-chip office-md-ref"
                                      onClick={async () => {
                                        const disk = await readOfficeMd(ref.path);
                                        setMdReader({
                                          title: ref.name,
                                          subtitle: ref.path,
                                          content: disk || ref.path,
                                          filePath: ref.path,
                                        });
                                      }}
                                    >
                                      <FileText size={11} color="var(--accent-blue)" />
                                      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                        {ref.name}
                                      </span>
                                    </button>
                                  ))}
                                </div>
                              )}
                            </>
                          );
                        })()}
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </main>

          {!archiveMode && (
            <div className="office-compose-wrap">
              {jumpBadgePresence.present && jumpBadgePresence.value && (
                <button
                  type="button"
                  className="glass-island-strong office-jump office-jump-anim"
                  data-closing={jumpBadgePresence.closing || undefined}
                  onClick={() => scrollToBottom('smooth')}
                >
                  <ArrowDown size={13} />
                  <span>{jumpBadgePresence.value} 条新消息</span>
                </button>
              )}

              <div
                className={`glass-island office-composer-island office-composer-card office-edge-bottom${tabEnter ? ' enter-bottom' : ''}${sendPulse ? ' is-send-pulse' : ''}`}
                data-dragover={composerDragOver || undefined}
                onDragOver={(e) => {
                  e.preventDefault();
                  if (!archiveMode && !composerDragOver) setComposerDragOver(true);
                }}
                onDragLeave={() => setComposerDragOver(false)}
                onDrop={handleComposerDrop}
              >
                <div className="accordion-grid" data-open={pendingImages.length > 0}>
                  <div className="accordion-inner">
                    {pendingImages.length > 0 && (
                      <div className="office-pending-images" style={{ paddingBottom: 2 }}>
                        {pendingImages.map((img, idx) => (
                          <div key={`${img.path}-${idx}`} className="office-image-thumb office-pending-thumb enter-swap">
                            {img.dataUrl ? (
                              <img src={img.dataUrl} alt={img.name} />
                            ) : (
                              <div style={{ width: '100%', height: '100%', display: 'grid', placeItems: 'center', fontSize: 10 }}>
                                {img.name}
                              </div>
                            )}
                            <button
                              type="button"
                              className="office-pending-remove"
                              title="移除图片"
                              onClick={() => setPendingImages((prev) => prev.filter((_, i) => i !== idx))}
                            >
                              <X size={9} />
                            </button>
                          </div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>

                <div className="accordion-grid" data-open={Boolean(replyToMsg)}>
                  <div className="accordion-inner">
                    {renderedReplyTo && (
                      <div className="office-quote-bar">
                        <span>
                          {slotById.get(renderedReplyTo.from_agent)?.name ?? renderedReplyTo.from_agent}: {renderedReplyTo.body}
                        </span>
                        <button
                          type="button"
                          className="icon-btn"
                          style={{ width: 18, height: 18 }}
                          title="取消引用"
                          onClick={() => setReplyToMsg(null)}
                        >
                          <X size={11} />
                        </button>
                      </div>
                    )}
                  </div>
                </div>

                <textarea
                  ref={composerRef}
                  className="office-composer-textarea"
                  rows={1}
                  aria-label="消息内容"
                  value={draft}
                  onPaste={handleComposerPaste}
                  onChange={(e) => {
                    const val = e.target.value;
                    setDraft(val);
                    if (val.endsWith('@')) setRecipientMenuOpen(true);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' && !e.shiftKey && !e.nativeEvent.isComposing) {
                      e.preventDefault();
                      void handleSend();
                    }
                  }}
                  placeholder="发消息…（键入 @ 点名 · Ctrl+V 粘贴图片）"
                />

                <div className="office-composer-bar">
                  <div className="office-composer-left">
                    <div ref={recipientWrapRef} className="office-mentions">
                      <button
                        type="button"
                        className="composer-chip office-mention-pill"
                        aria-expanded={recipientMenuOpen}
                        disabled={!mentionable.length}
                        data-selected={recipients.length > 0}
                        title={mentionable.length ? '选择提及的成员和投递方式（不选则仅记录消息）' : '暂无可提及的成员'}
                        onClick={() => setRecipientMenuOpen((v) => !v)}
                      >
                        <span>{recipientLabel}</span>
                        <ChevronDown
                          size={12}
                          style={{
                            transform: recipientMenuOpen ? 'rotate(180deg)' : 'rotate(0deg)',
                            transition: 'transform 0.24s var(--spring)',
                          }}
                        />
                      </button>
                      {recipients.length > 0 && (
                        <button
                          type="button"
                          className="office-mention-clear enter-swap"
                          title="清除提及"
                          onClick={() => setRecipients([])}
                        >
                          <X size={12} />
                        </button>
                      )}

                      {recipientMenuPresence.present && (
                        <div
                          className="glass-island-strong popover-up office-mention-popover"
                          data-closing={recipientMenuPresence.closing || undefined}
                        >
                          {[
                            { id: 'all', name: '全体成员', short: '全', online: true, avatarUrl: null },
                            ...mentionable.map((s) => ({
                              id: s.agentId,
                              name: s.name,
                              short: s.short,
                              avatarUrl: s.avatarUrl,
                              online: s.legacyMember?.online,
                            })),
                          ].map((opt) => {
                            const checked = recipients.includes(opt.id);
                            return (
                              <button
                                type="button"
                                key={opt.id}
                                className="composer-chip office-mention-option"
                                aria-pressed={checked}
                                onClick={() => {
                                  toggleRecipient(opt.id);
                                  if (draft.endsWith('@')) setDraft(draft.slice(0, -1));
                                  if (opt.id === 'all') {
                                    setRecipientMenuOpen(false);
                                    composerRef.current?.focus();
                                  }
                                }}
                              >
                                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                                  <span className="office-mention-avatar" aria-hidden="true">
                                    {opt.short}
                                    {opt.avatarUrl && (
                                      <img key={opt.avatarUrl} src={opt.avatarUrl} alt=""
                                        onError={(e) => { e.currentTarget.hidden = true; }} />
                                    )}
                                  </span>
                                  <span>@{opt.name}</span>
                                </span>
                                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                                  {opt.online != null && <span className={`status-dot ${opt.online ? 'online' : ''}`} />}
                                  <Check
                                    size={13}
                                    style={{
                                      opacity: checked ? 1 : 0,
                                      transform: checked ? 'scale(1)' : 'scale(0.5)',
                                      transition: 'opacity 0.16s ease, transform 0.2s var(--spring)',
                                      color: 'var(--accent-blue)',
                                    }}
                                  />
                                </span>
                              </button>
                            );
                          })}
                        </div>
                      )}
                    </div>

                    {recipients.length > 0 && (
                      <div className="enter-swap">
                        <UcGlassSelect
                          ariaLabel="投递方式"
                          minWidth={98}
                          value={replyPolicy}
                          options={REPLY_POLICY_OPTIONS}
                          onChange={setReplyPolicy}
                        />
                      </div>
                    )}

                    <button
                      type="button"
                      className="icon-btn"
                      title="添加图片"
                      onClick={() => imageInputRef.current?.click()}
                    >
                      <ImagePlus size={16} />
                    </button>
                  </div>

                  <button
                    type="button"
                    className={`composer-chip office-send-btn office-send-circle${sendPulse ? ' is-launching' : ''}`}
                    aria-label="发送"
                    title="发送 (Enter)"
                    disabled={sending || membersLoadedRoom !== activeRoom.id || (!draft.trim() && pendingImages.length === 0)}
                    onClick={() => void handleSend()}
                  >
                    {sending ? <Loader2 size={15} className="uc-spin" /> : <ArrowUp size={16} strokeWidth={2.4} />}
                  </button>
                </div>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Right Dual-Slot Column (1:1 unified with VR Garden GardenRightColumn) */}
      <div className="office-right-col">
        {/* Top Slot: Members & Search (independent slide-right enter/exit + pill pop) */}
        <div className="office-right-top-slot">
          {membersCardPresence.present && (
            <section
              className={`glass-island edge-right office-right-top-card${hasToggledInspectorRef.current ? ' office-slide-right' : tabEnter ? ' enter-right' : ''}`}
              data-closing={membersCardPresence.closing || undefined}
              aria-label="成员与查找"
            >
              <div className="office-panel-head">
                <span key={archiveMode || inspectorMode === 'search' ? 'search' : 'slots'} className="office-panel-head-title enter-swap">
                  {archiveMode || inspectorMode === 'search' ? '查找记录' : '成员'}
                </span>
                <div className="office-panel-head-actions">
                  {!archiveMode && (
                    <>
                      <button
                        type="button"
                        className={`icon-btn ${inspectorMode === 'slots' ? 'active' : ''}`}
                        title="成员"
                        onClick={() => setInspectorMode('slots')}
                      >
                        <Users size={15} />
                      </button>
                      <button
                        type="button"
                        className={`icon-btn ${inspectorMode === 'search' ? 'active' : ''}`}
                        title="查找聊天记录"
                        onClick={() => setInspectorMode('search')}
                      >
                        <Search size={15} />
                      </button>
                    </>
                  )}
                  <button
                    type="button"
                    className="icon-btn"
                    title="刷新"
                    onClick={() => {
                      if (archiveMode) void loadArchive();
                      else {
                        void loadDirectory();
                        void loadRoomContent(activeRoom.id, { silent: true });
                      }
                    }}
                  >
                    <RefreshCw size={14} className={msgLoading || archiveLoading ? 'uc-spin' : undefined} />
                  </button>
                  <button type="button" className="icon-btn" title="收起面板" onClick={() => setInspectorOpenAnimated(false)}>
                    <PanelRightClose size={15} />
                  </button>
                </div>
              </div>

              <div className="hairline" />

              {!archiveMode && inspectorMode === 'slots' && (
                <div key="slots" className="office-panel-body enter-swap">
                  {slots.length === 0 ? (
                    <div className="office-empty" style={{ padding: '14px 0' }}>暂无成员</div>
                  ) : (
                    <SidebarMemberList
                      members={slots.map((slot) => ({ ...slot, id: slot.agentId }))}
                      selectedId={expandedAgent}
                      onSelect={(id) => {
                        setEditingNickId(null);
                        setExpandedAgent(id);
                      }}
                      renderTrailing={(member) => {
                        const effectiveSessionId = member.activeSessionId || member.legacyMember?.sessionId || '';
                        const sample =
                          effectiveSessionId && contextSnapshots
                            ? contextSnapshots[effectiveSessionId] ?? null
                            : null;
                        return (
                          <span className="office-presence">
                            <ContextRing
                              memberKind={member.kind}
                              sessionKey={effectiveSessionId}
                              sample={sample}
                              readFailed={contextReadFailed}
                              memberOffline={!member.online}
                            />
                            <span
                              className={member.online ? 'status-dot online' : 'status-dot'}
                              role="img"
                              aria-label={member.online ? '在线' : '离线'}
                            />
                          </span>
                        );
                      }}
                    />
                  )}

                  <div className="accordion-grid" data-open={Boolean(selectedSlot)}>
                    <div className="accordion-inner">
                      {activeDrawerSlot && ((slot) => {
                        const slotMood = slot.legacyMember?.mood;
                        const slotEditingNick = editingNickId === slot.agentId;
                        const slotHandoverBusy = handoverBusyAgent === slot.agentId;
                        const slotMissingSession = slot.kind === 'local' && !slot.activeSessionId;
                        return (
                          <div
                            ref={profileRef}
                            key={slot.agentId}
                            className="enter-swap"
                            style={{ display: 'flex', flexDirection: 'column', gap: 10, paddingTop: 2 }}
                          >
                            <div className="hairline" />

                            {/* Member Profile Row: Avatar Picker + Inline Nickname Edit */}
                            <div className="office-profile-box">
                              <button
                                type="button"
                                onClick={() => openAvatarPicker(slot.agentId)}
                                className="office-avatar"
                                title="点击从外部文件夹选择头像并保存至本地数据目录"
                              >
                                {slot.avatarUrl ? <img src={slot.avatarUrl} alt={slot.name} /> : slot.short}
                                <span>
                                  <Camera size={13} />
                                </span>
                              </button>

                              <div style={{ flex: 1, minWidth: 0 }}>
                                {slotEditingNick ? (
                                  <input
                                    autoFocus
                                    value={nickDraft}
                                    onChange={(e) => setNickDraft(e.target.value)}
                                    onKeyDown={(e) => {
                                      if (e.key === 'Enter') {
                                        const clean = nickDraft.trim();
                                        if (clean) onUpdateMemberNick(slot.agentId, clean);
                                        setEditingNickId(null);
                                      } else if (e.key === 'Escape') {
                                        setEditingNickId(null);
                                      }
                                    }}
                                    onBlur={() => setEditingNickId(null)}
                                    style={{
                                      width: '100%',
                                      padding: '2px 6px',
                                      borderRadius: 6,
                                      background: 'var(--surface-input)',
                                      border: '1px solid var(--accent-blue)',
                                      fontSize: 12,
                                    }}
                                  />
                                ) : (
                                  <div style={{ display: 'flex', alignItems: 'center', gap: 4, minWidth: 0 }}>
                                    <span
                                      style={{
                                        fontSize: 12.5,
                                        fontWeight: 600,
                                        overflow: 'hidden',
                                        textOverflow: 'ellipsis',
                                        whiteSpace: 'nowrap',
                                      }}
                                    >
                                      {slot.name}
                                    </span>
                                    <button
                                      type="button"
                                      className="icon-btn"
                                      style={{ width: 20, height: 20 }}
                                      title="修改昵称"
                                      onClick={() => {
                                        setNickDraft(slot.name);
                                        setEditingNickId(slot.agentId);
                                      }}
                                    >
                                      <Pencil size={11} />
                                    </button>
                                  </div>
                                )}
                                <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                                  {slot.agentId} · {slot.kind === 'local' ? '本地' : '远程'}
                                  {slot.legacyMember?.wakeMethods?.includes('codex-dot') && ' · Dot 直连'}
                                </div>
                              </div>

                              {slot.avatarUrl && (
                                <button
                                  type="button"
                                  className="icon-btn"
                                  style={{ width: 22, height: 22 }}
                                  title="恢复默认头像"
                                  onClick={() => onUpdateMemberAvatar(slot.agentId, null)}
                                >
                                  <RotateCcw size={11} />
                                </button>
                              )}
                            </div>

                            {/* Restored v1 Mood Display (Intensity/Age Dual Card or VAD Triple Card) */}
                            {slotMood && (
                              typeof slotMood.intensity === 'number' ? (
                                <div
                                  className="mono"
                                  style={{ display: 'grid', gridTemplateColumns: '1.2fr 1fr', gap: 7, fontSize: 11 }}
                                >
                                  {(() => {
                                    const isEmpty = Boolean(slotMood.empty);
                                    const amp = slotMood.intensity ?? 0;
                                    const pct = isEmpty ? 0 : Math.max(0, Math.min(100, Math.round(amp * 100)));
                                    const mins = slotMood.ageMinutes;
                                    const ageText =
                                      isEmpty || typeof mins !== 'number' || !Number.isFinite(mins)
                                        ? '--'
                                        : mins < 2
                                          ? '刚刚'
                                          : mins < 60
                                            ? `${Math.round(mins)}分钟前`
                                            : mins < 1440
                                              ? `${Math.round(mins / 60)}小时前`
                                              : `${Math.round(mins / 1440)}天前`;
                                    return (
                                      <>
                                        <div className="office-mood-card">
                                          <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                            {isEmpty ? '平静' : slotMood.label}
                                          </div>
                                          <div className="office-mood-track">
                                            <div className="office-mood-fill" style={{ width: `${pct}%` }} />
                                          </div>
                                        </div>
                                        <div className="office-mood-card">
                                          <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                            {isEmpty ? '余温 --' : `${ageText} · ${pct}%`}
                                          </div>
                                          <div className="office-mood-track" />
                                        </div>
                                      </>
                                    );
                                  })()}
                                </div>
                              ) : (
                                <div
                                  className="mono"
                                  style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 7, fontSize: 11 }}
                                >
                                  {[
                                    { k: 'V', v: slotMood.valence },
                                    { k: 'A', v: slotMood.arousal },
                                    { k: 'D', v: slotMood.dominance },
                                  ].map((item) => {
                                    const isEmpty = Boolean(slotMood.empty);
                                    const signed = isEmpty
                                      ? '--'
                                      : item.v >= 0
                                        ? `+${item.v.toFixed(2)}`
                                        : item.v.toFixed(2);
                                    const pct = isEmpty ? 0 : Math.max(0, Math.min(100, Math.round(((item.v + 1) / 2) * 100)));
                                    return (
                                      <div key={item.k} className="office-mood-card">
                                        <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                          {item.k} {signed}
                                        </div>
                                        <div className="office-mood-track">
                                          <div className="office-mood-fill" style={{ width: `${pct}%` }} />
                                        </div>
                                      </div>
                                    );
                                  })}
                                </div>
                              )
                            )}

                            {slotMood && (
                              <>
                                <div
                                  className="mono"
                                  style={{
                                    fontSize: 11,
                                    color: 'var(--text-secondary)',
                                    overflow: 'hidden',
                                    textOverflow: 'ellipsis',
                                    whiteSpace: 'nowrap',
                                  }}
                                  title={[slotMood.label, slotMood.moodLabel, slotMood.cause, slot.legacyMember?.workspace]
                                    .filter(Boolean)
                                    .join(' · ')}
                                >
                                  {[slotMood.label, slotMood.moodLabel, slot.legacyMember?.workspace]
                                    .filter(Boolean)
                                    .join(' · ')}
                                </div>
                                {slotMood.cause && !slotMood.empty && (
                                  <div
                                    style={{
                                      fontSize: 11,
                                      color: 'var(--text-muted)',
                                      lineHeight: 1.45,
                                      overflow: 'hidden',
                                      textOverflow: 'ellipsis',
                                      whiteSpace: 'nowrap',
                                    }}
                                    title={slotMood.cause}
                                  >
                                    {slotMood.cause}
                                  </div>
                                )}
                              </>
                            )}

                            {!slot.roomMember && (
                              <button
                                type="button"
                                className="ghost-btn"
                                style={{ width: '100%', padding: '6px 0', fontSize: 12 }}
                                disabled={membersLoadedRoom !== activeRoom.id}
                                onClick={() => void handleJoinSlot(slot)}
                              >
                                <Plus size={12} />
                                加入当前群聊
                              </button>
                            )}

                            {slot.handoverInProgress && (
                              <div className="office-btn-grid-2">
                                <button
                                  type="button"
                                  className="ghost-btn"
                                  disabled={slotHandoverBusy}
                                  onClick={() => void handleHandoverCancel(slot)}
                                >
                                  取消交接
                                </button>
                                <button
                                  type="button"
                                  className="ghost-btn"
                                  disabled={slotHandoverBusy}
                                  onClick={() => void handleHandoverRecover(slot)}
                                >
                                  恢复
                                </button>
                              </div>
                            )}

                            {/* Restored v1 Native .ghost-btn 3×2 Action Grids */}
                            <div className="office-btn-grid-3">
                              <button
                                type="button"
                                className="ghost-btn"
                                disabled={slot.roomMember ? (slotMissingSession || !mentionable.includes(slot)) : false}
                                onClick={() => {
                                  if (slot.roomMember) void handleRoomWake(slot);
                                  else onMemberAction(slot.agentId, 'wake');
                                }}
                              >
                                唤醒
                              </button>
                              <button
                                type="button"
                                className="ghost-btn"
                                disabled={
                                  slotHandoverBusy ||
                                  slot.handoverInProgress ||
                                  membersLoadedRoom !== activeRoom.id
                                }
                                title={
                                  membersLoadedRoom !== activeRoom.id
                                    ? '成员列表尚未加载完成'
                                    : undefined
                                }
                                onClick={() =>
                                  openSlotPicker(
                                    slot,
                                    slot.kind === 'local' ? 'handover' : 'ext_sync',
                                  )
                                }
                              >
                                <Link2 size={11} />
                                绑定
                              </button>
                              <button
                                type="button"
                                className="ghost-btn danger"
                                onClick={() => {
                                  if (slot.roomMember) void handleRemoveSlot(slot);
                                  else onMemberAction(slot.agentId, 'kick');
                                }}
                              >
                                {slot.roomMember ? '移出' : '断开'}
                              </button>
                            </div>

                            <div className="office-btn-grid-3">
                              <button
                                type="button"
                                className="ghost-btn"
                                onClick={() =>
                                  setFilterMemberId((cur) => (cur === slot.agentId ? null : slot.agentId))
                                }
                              >
                                <Filter size={11} />
                                {filterMemberId === slot.agentId ? '看全部' : '只看TA'}
                              </button>
                              <button
                                type="button"
                                className="ghost-btn"
                                onClick={() => onJumpMemberPermanent(slot.agentId)}
                              >
                                <BrainCircuit size={11} />
                                永久层
                              </button>
                              <button
                                type="button"
                                className="ghost-btn"
                                onClick={() => onMemberAction(slot.agentId, 'unbind')}
                              >
                                <Unlink size={11} />
                                解绑
                              </button>
                            </div>
                          </div>
                        );
                      })(activeDrawerSlot)}
                    </div>
                  </div>
                </div>
              )}

              {(archiveMode || inspectorMode === 'search') && (
                <div key="search" className="office-panel-body enter-swap">
                  <div style={{ position: 'relative', display: 'flex', alignItems: 'center' }}>
                    <input
                      value={searchQuery}
                      onChange={(e) => setSearchQuery(e.target.value)}
                      autoFocus
                      placeholder="搜索消息关键词…"
                      style={{
                        width: '100%',
                        padding: searchQuery ? '7px 28px 7px 10px' : '7px 10px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-input)',
                        border: '1px solid var(--border-glass)',
                        fontSize: 12,
                      }}
                    />
                    {searchQuery && (
                      <button
                        type="button"
                        className="icon-btn"
                        onClick={() => setSearchQuery('')}
                        style={{ position: 'absolute', right: 4, width: 20, height: 20 }}
                      >
                        <X size={11} />
                      </button>
                    )}
                  </div>
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                    {searchHits.length === 0 ? (
                      <div className="fade-in" style={{ fontSize: 12, color: 'var(--text-muted)', padding: '14px 4px', textAlign: 'center' }}>
                        没有匹配的消息
                      </div>
                    ) : (
                      searchHits.map((hit) => (
                        <button
                          type="button"
                          key={hit.id}
                          className="composer-chip office-search-hit"
                          onClick={() => jumpToMessage(hit.id)}
                        >
                          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 10.5, color: 'var(--text-muted)', marginBottom: 2 }}>
                            <span>{hit.sender}</span>
                            <span className="mono">{hit.time}</span>
                          </div>
                          <div
                            style={{
                              fontSize: 12,
                              color: 'var(--text-primary)',
                              display: '-webkit-box',
                              WebkitLineClamp: 2,
                              WebkitBoxOrient: 'vertical',
                              overflow: 'hidden',
                            }}
                          >
                            {hit.text}
                          </div>
                        </button>
                      ))
                    )}
                  </div>
                </div>
              )}
            </section>
          )}

          {membersPillPresence.present && (
            <button
              type="button"
              className={`glass-island edge-right office-right-pill${hasToggledInspectorRef.current ? ' office-pill-anim' : tabEnter ? ' enter-right' : ''}`}
              data-closing={membersPillPresence.closing || undefined}
              style={{ position: 'absolute', top: 0, right: 0 }}
              title="展开成员"
              onClick={() => setInspectorOpenAnimated(true)}
            >
              <PanelRightOpen size={15} />
              <span>{inspectorMode === 'search' ? '查找' : '成员'}</span>
            </button>
          )}
        </div>

        {/* Bottom Slot: Workspaces / Rooms (pinned to bottom, exact VR Garden pattern) */}
        <div className="office-right-bottom-slot">
          {roomsCardPresence.present && (
            <section
              className={`glass-island edge-right office-edge-right-2 office-right-bottom-card${hasToggledRoomsRef.current ? ' office-slide-right' : tabEnter ? ' enter-right' : ''}`}
              data-closing={roomsCardPresence.closing || undefined}
              aria-label="工作区"
            >
              <div className="office-panel-head">
                <span className="office-panel-head-title">
                  <span
                    className={`status-dot ${sseConnected ? 'online' : ''}`}
                    title={sseConnected ? '实时连接' : '定时刷新'}
                  />
                  <span>工作区</span>
                </span>
                <div className="office-panel-head-actions">
                  <button
                    type="button"
                    className="icon-btn"
                    title="添加工作区"
                    onClick={() => setAddWsOpen(true)}
                  >
                    <Plus size={15} />
                  </button>
                  <button
                    type="button"
                    className={`icon-btn ${archiveMode ? 'active' : ''}`}
                    title="旧版消息"
                    aria-pressed={archiveMode}
                    onClick={() => setArchiveMode((v) => !v)}
                  >
                    <History size={15} />
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    title="收起工作区"
                    onClick={() => setRoomsOpenAnimated(false)}
                  >
                    <PanelRightClose size={15} />
                  </button>
                </div>
              </div>

              <div className="hairline" />

              <div className="office-rooms-list">
                {/* Pinned #大厅 */}
                {(() => {
                  const selected = !archiveMode && activeRoom.id === lobbyRoom.id;
                  const unread = unreadByRoom[lobbyRoom.id] ?? 0;
                  return (
                    <div key={lobbyRoom.id} className="office-room-row">
                      <button
                        type="button"
                        className={`nav-item-btn ${selected ? 'active' : ''}`}
                        onClick={() => {
                          setArchiveMode(false);
                          setActiveRoomId(lobbyRoom.id);
                        }}
                      >
                        <span className="office-room-label">
                          <Hash size={14} color={selected ? 'var(--accent-blue)' : undefined} />
                          <span>大厅</span>
                        </span>
                        {unread > 0 && <span className="office-room-unread">{unread}</span>}
                      </button>
                    </div>
                  );
                })()}

                {workspaceRooms.length > 0 && <div className="hairline" style={{ margin: '3px 0' }} />}

                {workspaceRooms.map((room) => {
                  const selected = !archiveMode && activeRoom.id === room.id;
                  const unread = unreadByRoom[room.id] ?? 0;
                  const ws = workspaceById.get(room.workspace_id);
                  const label = normalizeRoomName(room.name);
                  return (
                    <div key={room.id} className="office-room-row">
                      <button
                        type="button"
                        className={`nav-item-btn ${selected ? 'active' : ''}`}
                        title={ws?.path || label}
                        onClick={() => {
                          setArchiveMode(false);
                          setActiveRoomId(room.id);
                        }}
                      >
                        <span className="office-room-label">
                          <Folder size={14} color={selected ? 'var(--accent-blue)' : undefined} />
                          <span>{label}</span>
                        </span>
                        {unread > 0 && <span className="office-room-unread">{unread}</span>}
                      </button>
                      <button
                        type="button"
                        className="icon-btn office-room-archive"
                        title="归档群聊"
                        onClick={() => void handleArchiveRoom(room)}
                      >
                        <Archive size={12} />
                      </button>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {roomsPillPresence.present && (
            <button
              type="button"
              className={`glass-island edge-right office-edge-right-2 office-right-pill${hasToggledRoomsRef.current ? ' office-pill-anim' : tabEnter ? ' enter-right' : ''}`}
              data-closing={roomsPillPresence.closing || undefined}
              style={{ position: roomsCardPresence.present ? 'absolute' : 'relative', bottom: 0, right: 0 }}
              title="展开工作区"
              onClick={() => setRoomsOpenAnimated(true)}
            >
              <span className={`status-dot ${sseConnected ? 'online' : ''}`} />
              <span>{archiveMode ? '旧版消息' : isLobbyRoom(activeRoom) ? '大厅' : normalizeRoomName(activeRoom.name)}</span>
              <PanelRightOpen size={14} />
            </button>
          )}
        </div>
      </div>

      {/* Hidden File Pickers */}
      <input
        ref={avatarInputRef}
        type="file"
        accept="image/*"
        style={{ display: 'none' }}
        onChange={(e) => {
          void handleAvatarFileSelected(e.target.files);
          e.target.value = '';
        }}
      />
      <input
        ref={imageInputRef}
        type="file"
        accept="image/*"
        multiple
        style={{ display: 'none' }}
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          if (files.length > 0) void addImageFiles(files);
          e.target.value = '';
        }}
      />

      {/* Register Workspace Modal */}
      {addWsPresence.present && (
        <div
          className="backdrop-in"
          data-closing={addWsPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={(e) => {
            if (e.target === e.currentTarget) setAddWsOpen(false);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal)',
            background: 'var(--backdrop-scrim-soft)',
            backdropFilter: 'blur(10px)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            style={{ width: 'min(380px, 90vw)', padding: 16, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
              <span style={{ fontWeight: 600, fontSize: 13 }}>添加工作区</span>
              <button type="button" className="icon-btn" onClick={() => setAddWsOpen(false)}>
                <X size={14} />
              </button>
            </div>
            <input
              value={addWsName}
              onChange={(e) => setAddWsName(e.target.value)}
              placeholder="工作区名称"
              style={{
                padding: '7px 10px',
                borderRadius: 'var(--radius-control)',
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <input
                value={addWsPath}
                onChange={(e) => setAddWsPath(e.target.value)}
                placeholder="工作区路径"
                style={{
                  flex: 1,
                  minWidth: 0,
                  padding: '7px 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                  fontSize: 12.5,
                }}
              />
              <button
                type="button"
                className="ghost-btn"
                style={{ flexShrink: 0, fontSize: 12, padding: '6px 9px' }}
                onClick={async () => {
                  try {
                    const picked = await pickFolder('工作区目录');
                    if (picked) {
                      setAddWsPath(picked);
                      if (!addWsName.trim()) {
                        const leaf = picked.replace(/[\\/]+$/, '').split(/[\\/]/).pop() || '';
                        if (leaf) setAddWsName(leaf);
                      }
                    }
                  } catch {
                    onNotify('选择目录失败');
                  }
                }}
              >
                <FolderOpen size={12} />
                选择目录
              </button>
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button type="button" className="ghost-btn" onClick={() => setAddWsOpen(false)}>
                取消
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={addWsBusy || !addWsPath.trim()}
                onClick={() => void handleRegisterWorkspace()}
              >
                {addWsBusy ? '添加中…' : '添加'}
              </button>
            </div>
          </div>
        </div>
      )}

      {/* Lightbox Image Modal */}
      {lightboxPresence.present && lightboxPresence.value && (
        <div
          className="backdrop-in"
          data-closing={lightboxPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={() => setLightboxImage(null)}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal)',
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(10px)',
            display: 'grid',
            placeItems: 'center',
            padding: 28,
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-spring"
            onClick={(e) => e.stopPropagation()}
            style={{ maxWidth: '88vw', maxHeight: '86vh', padding: 14, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <span className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {lightboxPresence.value.name}
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={() => void openExternalPath(lightboxPresence.value!.path)}
                >
                  <ExternalLink size={12} />
                  打开
                </button>
                <button type="button" className="icon-btn" onClick={() => setLightboxImage(null)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <img
              src={lightboxPresence.value.src}
              alt={lightboxPresence.value.name}
              style={{ maxWidth: '82vw', maxHeight: '74vh', borderRadius: 'var(--radius-control)', objectFit: 'contain' }}
            />
          </div>
        </div>
      )}

      {/* Markdown Reader Modal */}
      {mdReaderPresence.present && mdReaderPresence.value && (
        <div
          className="backdrop-in"
          data-closing={mdReaderPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={() => setMdReader(null)}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal)',
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(10px)',
            display: 'grid',
            placeItems: 'center',
            padding: 28,
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-spring"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 'min(720px, 90vw)', maxHeight: '82vh', padding: 20, display: 'flex', flexDirection: 'column', gap: 12 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <div style={{ minWidth: 0 }}>
                <div style={{ fontSize: 14.5, fontWeight: 600, display: 'flex', alignItems: 'center', gap: 6 }}>
                  <FileText size={14} color="var(--accent-blue)" />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {mdReaderPresence.value.title}
                  </span>
                </div>
                <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)', marginTop: 2 }}>
                  {mdReaderPresence.value.subtitle}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={async () => {
                    try {
                      await copyText(mdReaderPresence.value!.content);
                      onNotify('已复制');
                    } catch {
                      onNotify('复制失败');
                    }
                  }}
                >
                  <Copy size={15} />
                  复制
                </button>
                {mdReaderPresence.value.filePath && (
                  <button
                    type="button"
                    className="ghost-btn"
                    style={{ fontSize: 11.5, padding: '4px 9px' }}
                    onClick={() => void openExternalPath(mdReaderPresence.value!.filePath!)}
                  >
                    <ExternalLink size={12} />
                    打开
                  </button>
                )}
                <button type="button" className="icon-btn" onClick={() => setMdReader(null)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <div className="hairline" />
            <div
              className="bubble-selectable"
              style={{ flex: 1, overflowY: 'auto', whiteSpace: 'pre-wrap', fontSize: 13.5, lineHeight: 1.7 }}
            >
              {mdReaderPresence.value.content}
            </div>
          </div>
        </div>
      )}

      {/* Session Handover / Garden↔Media Sync Picker Modal (NO office sync block!) */}
      {pickerPresence.present && pickerPresence.value && (() => {
        // M6: the open picker must not trust the snapshot captured when it opened.
        // Prefer the live slot for this agent from the latest loaded room members.
        const slotForPicker = slotById.get(pickerPresence.value.agentId);
        const pickerLive = slotForPicker ?? pickerPresence.value;
        const pickerMembersReady =
          pickerMode !== 'handover' ||
          (membersLoadedRoom === activeRoom.id && slotById.has(pickerPresence.value.agentId));
        return (
        <div
          className="backdrop-in"
          data-closing={pickerPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={(e) => {
            if (e.target === e.currentTarget) closePicker();
          }}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal-nested)',
            pointerEvents: 'auto',
            background: 'var(--backdrop-scrim-soft)',
            backdropFilter: 'blur(10px)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(520px, 88vw)',
              maxHeight: '76vh',
              borderRadius: 'var(--radius-island)',
              padding: '15px 17px 17px',
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              border: '1px solid var(--border-glass)',
            }}
          >
            {/* Header */}
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                <span style={{ fontWeight: 600, fontSize: 13.5 }}>
                  {pickerLive.name} · {pickerMode === 'handover' ? '选择会话' : '花园与媒体'}
                </span>
                {bindSource && (
                  <span
                    style={{
                      fontSize: 10,
                      padding: '1px 6px',
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-chip)',
                      color: 'var(--text-secondary)',
                    }}
                  >
                    {bindSource === 'plugin-live' ? '实时' : bindSource === 'plugin-cache' ? '缓存' : '已登记'}
                  </span>
                )}
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <button
                  type="button"
                  className="icon-btn"
                  title="刷新"
                  onClick={() => void loadMemberWorkspaces(pickerLive.agentId, pickerLive.activeSessionId)}
                >
                  <RefreshCw size={13} className={bindLoading ? 'uc-spin' : undefined} />
                </button>
                <button type="button" className="icon-btn" onClick={closePicker}>
                  <X size={14} />
                </button>
              </div>
            </div>

            <div className="hairline" />

            {/* Mode Switcher inside Binding Modal (Current Room Session vs Garden↔Media Sync) */}
            {pickerLive.kind === 'local' && (
              <div className="office-btn-grid-2">
                <button
                  type="button"
                  className="ghost-btn"
                  aria-pressed={pickerMode === 'handover'}
                  style={
                    pickerMode === 'handover'
                      ? { borderColor: 'var(--accent-blue)', background: 'var(--accent-blue-soft)', color: 'var(--accent-blue)' }
                      : undefined
                  }
                  onClick={() => setPickerMode('handover')}
                >
                  当前房间会话
                </button>
                <button
                  type="button"
                  className="ghost-btn"
                  aria-pressed={pickerMode === 'ext_sync'}
                  style={
                    pickerMode === 'ext_sync'
                      ? { borderColor: 'var(--accent-blue)', background: 'var(--accent-blue-soft)', color: 'var(--accent-blue)' }
                      : undefined
                  }
                  onClick={() => {
                    setPickerMode('ext_sync');
                    void loadExtBindings(pickerLive.agentId);
                  }}
                >
                  花园与媒体
                </button>
              </div>
            )}

            {/* Garden ↔ Media sync ONLY (office sync removed completely) */}
            {pickerMode === 'ext_sync' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span id="uc-sw-garden-media" style={{ fontSize: 12, fontWeight: 500, color: 'var(--text-secondary)' }}>
                    同步花园与媒体会话
                  </span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={gardenMediaSync}
                    aria-labelledby="uc-sw-garden-media"
                    data-checked={gardenMediaSync}
                    disabled={syncBusy}
                    onClick={async () => {
                      const id = pickerLive.agentId;
                      const next = !gardenMediaSync;
                      setSyncBusy(true);
                      const r = await setWakeSync(id, next);
                      setSyncBusy(false);
                      if (r.ok) setGardenMediaSync(next);
                    }}
                  />
                </div>
                {!gardenMediaSync && (
                  <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 6 }}>
                    {([
                      ['garden', '花园'],
                      ['media', '媒体'],
                    ] as const).map(([key, label]) => {
                      const active = extPurpose === key;
                      const bound = Boolean(extBindings[key]);
                      return (
                        <button
                          type="button"
                          key={key}
                          onClick={() => setExtPurpose(key)}
                          style={{
                            padding: '5px 8px',
                            borderRadius: 'var(--radius-control)',
                            fontSize: 12,
                            fontWeight: active ? 600 : 500,
                            border: active ? '1px solid var(--accent-blue)' : '1px solid var(--hairline)',
                            background: active ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
                            color: active ? 'var(--accent-blue)' : 'var(--text-secondary)',
                            display: 'inline-flex',
                            alignItems: 'center',
                            justifyContent: 'center',
                            gap: 5,
                            cursor: 'pointer',
                          }}
                        >
                          <span className={`status-dot ${bound ? 'online' : ''}`} style={{ width: 6, height: 6 }} />
                          {label}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            )}

            {/* Search */}
            <div style={{ position: 'relative' }}>
              <Search
                size={12}
                style={{
                  position: 'absolute',
                  left: 11,
                  top: '50%',
                  transform: 'translateY(-50%)',
                  color: 'var(--text-muted)',
                }}
              />
              <input
                value={bindSearch}
                onChange={(e) => setBindSearch(e.target.value)}
                placeholder="搜索会话"
                style={{
                  width: '100%',
                  padding: '6px 12px 6px 30px',
                  borderRadius: 'var(--radius-pill)',
                  border: '1px solid var(--hairline)',
                  background: 'var(--surface-subtle)',
                  fontSize: 12,
                }}
              />
            </div>

            {/* Session List */}
            <div style={{ flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 5 }}>
              {bindLoading && bindWorkspaces.length === 0 && (
                <div style={{ padding: '24px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                  <Loader2 size={13} className="uc-spin" />
                </div>
              )}
              {!bindLoading && bindError && (
                <div style={{ padding: '18px 0', textAlign: 'center', color: 'var(--accent-red)', fontSize: 12 }}>
                  {bindError}
                </div>
              )}
              {!bindLoading && !bindError && filteredBindWorkspaces.length === 0 && (
                <div style={{ padding: '24px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                  暂无可用会话
                </div>
              )}
              {filteredBindWorkspaces.map((ws) => {
                const wsKey = ws.path || ws.name;
                const isOpen = bindSearch.trim().length > 0 || (bindExpanded[wsKey] ?? filteredBindWorkspaces.length === 1);
                return (
                  <div key={wsKey} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                    <button
                      type="button"
                      className="composer-chip"
                      title={ws.path || ws.name}
                      onClick={() => setBindExpanded((prev) => ({ ...prev, [wsKey]: !isOpen }))}
                      style={{
                        width: '100%',
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '6px 9px',
                        borderRadius: 'var(--radius-control)',
                        textAlign: 'left',
                      }}
                    >
                      <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                        {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                        <Folder size={12} color="var(--accent-blue)" />
                        <span style={{ fontSize: 12, fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                          {ws.name}
                        </span>
                      </span>
                      <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                        {ws.sessions.length}
                      </span>
                    </button>
                    <div className="accordion-grid" data-open={isOpen}>
                      <div className="accordion-inner">
                        <div style={{ paddingLeft: 16, display: 'flex', flexDirection: 'column', gap: 2 }}>
                          {ws.sessions.length === 0 ? (
                            <div style={{ padding: '6px 9px', fontSize: 11.5, color: 'var(--text-muted)' }}>
                              暂无会话
                            </div>
                          ) : ws.sessions.map((s) => {
                            const activePurpose: NonOfficePurpose = gardenMediaSync ? 'garden' : extPurpose;
                            const isBound =
                              pickerMode === 'handover'
                                ? pickerLive.activeSessionId === s.sessionId
                                : extBindings[activePurpose] === s.sessionId;
                            const isBusy = bindingSessionId === s.sessionId;
                            return (
                              <button
                                type="button"
                                key={s.sessionId}
                                className="composer-chip"
                                disabled={
                                  Boolean(bindingSessionId) ||
                                  (pickerMode === 'handover' && (isBound || !pickerMembersReady))
                                }
                                title={
                                  pickerMode === 'handover' && !pickerMembersReady
                                    ? '当前房间成员尚未加载完成'
                                    : undefined
                                }
                                onClick={async () => {
                                  if (pickerMode === 'handover') {
                                    // Submit the LIVE slot (latest loaded members), not the
                                    // snapshot captured when the picker opened.
                                    if (!pickerMembersReady) return;
                                    await handleHandoverSelect(pickerLive, s.sessionId, ws.path || '');
                                    return;
                                  }
                                  setBindingSessionId(s.sessionId);
                                  const ok = await onBindSession(
                                    pickerLive.agentId,
                                    s.sessionId,
                                    ws.path,
                                    activePurpose,
                                  );
                                  setBindingSessionId(null);
                                  if (ok) {
                                    if (gardenMediaSync) {
                                      setExtBindings({ garden: s.sessionId, media: s.sessionId });
                                      closePicker();
                                    } else {
                                      setExtBindings((prev) => ({ ...prev, [activePurpose]: s.sessionId }));
                                    }
                                  }
                                }}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 8,
                                  padding: '6px 9px',
                                  borderRadius: 'var(--radius-control)',
                                  background: isBound
                                    ? 'color-mix(in srgb, var(--accent-green) 10%, transparent)'
                                    : undefined,
                                  textAlign: 'left',
                                }}
                              >
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0, flex: 1 }}>
                                  {isBound && <span className="status-dot online" />}
                                  <span style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                    {s.title || s.sessionId}
                                  </span>
                                </span>
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                                  <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                                    {formatSessionTime(s.updatedAt || s.createdAt)}
                                  </span>
                                  {isBusy ? (
                                    <Loader2 size={11} className="uc-spin" />
                                  ) : isBound ? (
                                    <span style={{ fontSize: 10, color: 'var(--accent-green)' }}>当前</span>
                                  ) : null}
                                </span>
                              </button>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })}

              {otherBindWorkspaces.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4, marginTop: 4 }}>
                  <div className="hairline" />
                  <button
                    type="button"
                    className="composer-chip"
                    onClick={() => setOtherWsOpen((v) => !v)}
                    style={{
                      width: '100%',
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 8,
                      padding: '5px 9px',
                      borderRadius: 'var(--radius-control)',
                      color: 'var(--text-muted)',
                      fontSize: 11.5,
                      textAlign: 'left',
                    }}
                  >
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                      {otherWsOpen || bindSearch.trim().length > 0 ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                      <span>其他工作区</span>
                    </span>
                    <span className="mono" style={{ fontSize: 10 }}>{otherBindWorkspaces.length}</span>
                  </button>
                  <div className="accordion-grid" data-open={otherWsOpen || bindSearch.trim().length > 0}>
                    <div className="accordion-inner">
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                        {otherBindWorkspaces.map((ws) => {
                          const wsKey = `other:${ws.path || ws.name}`;
                          const isOpen = bindSearch.trim().length > 0 || Boolean(bindExpanded[wsKey]);
                          return (
                            <div key={wsKey} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                              <button
                                type="button"
                                className="composer-chip"
                                title={ws.path || ws.name}
                                onClick={() => setBindExpanded((prev) => ({ ...prev, [wsKey]: !isOpen }))}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 8,
                                  padding: '5px 9px',
                                  borderRadius: 'var(--radius-control)',
                                  color: 'var(--text-secondary)',
                                  textAlign: 'left',
                                }}
                              >
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                                  {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                                  <Folder size={12} color="var(--text-muted)" />
                                  <span style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                    {ws.name}
                                  </span>
                                </span>
                                <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                                  {ws.sessions.length}
                                </span>
                              </button>
                              <div className="accordion-grid" data-open={isOpen}>
                                <div className="accordion-inner">
                                  <div style={{ paddingLeft: 16, display: 'flex', flexDirection: 'column', gap: 2 }}>
                                    {ws.sessions.length === 0 ? (
                                      <div style={{ padding: '5px 9px', fontSize: 11, color: 'var(--text-muted)' }}>
                                        暂无会话
                                      </div>
                                    ) : ws.sessions.map((s) => (
                                      <button
                                        type="button"
                                        key={s.sessionId}
                                        disabled
                                        title={`路径与当前群聊不一致：${ws.path}`}
                                        style={{
                                          width: '100%',
                                          display: 'flex',
                                          alignItems: 'center',
                                          justifyContent: 'space-between',
                                          gap: 8,
                                          padding: '5px 9px',
                                          borderRadius: 'var(--radius-control)',
                                          opacity: 0.5,
                                          cursor: 'not-allowed',
                                          textAlign: 'left',
                                        }}
                                      >
                                        <span style={{ fontSize: 11.5, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                          {s.title || s.sessionId}
                                        </span>
                                        <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)', flexShrink: 0 }}>
                                          {formatSessionTime(s.updatedAt || s.createdAt)}
                                        </span>
                                      </button>
                                    ))}
                                  </div>
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </div>
        </div>
        );
      })()}
    </div>
  );
}
