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
  Mail,
  PanelLeftClose,
  PanelLeftOpen,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Plus,
  RefreshCw,
  RotateCcw,
  Search,
  Settings,
  Trash2,
  Users,
  X,
} from 'lucide-react';
import {
  archiveOfficeV2Room,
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
import { ContextRing } from '../components/ContextRing';
import type { ContextRingSample } from '../components/contextRingState';
import {
  classifyMemberById,
  type MemberClassificationEvidence,
} from '../utils/memberClassification';
import { copyText } from '../utils/clipboard';

export interface TaskAssignPayload {
  title: string;
  assigneeId: OfficeMember['id'];
  timeoutMinutes: number;
  note: string;
}

interface OfficePageProps {
  entered: boolean;
  dotWakeEnabled: boolean;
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
  onOpenDotWakeSettings: () => void;
  onNotify: (msg: string) => void;
}

type InspectorMode = 'slots' | 'search';
type NonOfficePurpose = 'garden' | 'media';
type DeliveryBucket = 'ledgered' | 'in_flight' | 'delivered' | 'failed';

const REPLY_POLICY_OPTIONS: ReadonlyArray<{ value: OfficeV2ReplyPolicy; label: string }> = [
  { value: 'none', label: '不回收到' },
  { value: 'on_done', label: '干完再回' },
  { value: 'needed', label: '需回复' },
];

const DELIVERY_BUCKET_META: Record<DeliveryBucket, { label: string; color: string; bg: string; border: string }> = {
  ledgered: {
    label: '已入账',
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
  if (status === 'delivered') return 'delivered';
  if (status === 'accepted' || status === 'queued') return 'in_flight';
  if (status === 'ledgered') return 'ledgered';
  return 'failed';
}

function summarizeDeliveries(deliveries: OfficeV2Delivery[]): DeliveryBucket {
  if (deliveries.length === 0) return 'ledgered';
  let hasDelivered = false;
  let hasInFlight = false;
  let hasFailed = false;
  for (const d of deliveries) {
    const b = mapDeliveryBucket(d.status);
    if (b === 'delivered') hasDelivered = true;
    else if (b === 'in_flight') hasInFlight = true;
    else if (b === 'failed') hasFailed = true;
  }
  if (hasFailed && !hasDelivered && !hasInFlight) return 'failed';
  if (hasInFlight) return 'in_flight';
  if (hasDelivered) return 'delivered';
  if (hasFailed) return 'failed';
  return 'ledgered';
}

function isLobbyRoom(room: OfficeV2Room): boolean {
  // Match the reserved backend identity, not a user-chosen workspace label.
  return room.id === 'room_lobby' && room.workspace_id === 'ws_lobby';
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
  wakeMethods: string[];
  legacyMember: OfficeMember | null;
  roomMember: OfficeV2RoomMember | null;
}

export function OfficePage({
  entered,
  dotWakeEnabled,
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
  onBindSession,
  onUpdateMemberAvatar,
  onUpdateMemberNick,
  onTaskAction: _onTaskAction,
  onJumpMemberPermanent,
  onOpenDotWakeSettings,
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

  const [roomsOpen, setRoomsOpen] = useState(true);
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [inspectorMode, setInspectorMode] = useState<InspectorMode>('slots');
  const [bossAvatarBroken, setBossAvatarBroken] = useState(false);

  useEffect(() => {
    setBossAvatarBroken(false);
  }, [bossAvatarUrl]);
  const effectiveBossAvatarUrl = bossAvatarBroken ? bossAvatarFallbackUrl : bossAvatarUrl;

  // ── Office v2 Rooms & Workspaces ──────────────────────────────────────────
  const [workspaces, setWorkspaces] = useState<OfficeV2Workspace[]>([]);
  const [rooms, setRooms] = useState<OfficeV2Room[]>([]);
  const [activeRoomId, setActiveRoomId] = useState<string>(LOBBY_FALLBACK.id);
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
  const listEndRef = useRef<HTMLDivElement | null>(null);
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
        wakeMethods: lm?.wakeMethods ?? [],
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
        wakeMethods: lm.wakeMethods ?? [],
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

  // ── API Loaders ───────────────────────────────────────────────────────────
  const loadDirectory = useCallback(async () => {
    const [wsRes, roomRes] = await Promise.all([
      fetchOfficeV2Workspaces(),
      fetchOfficeV2Rooms(false),
    ]);
    if (wsRes.ok && wsRes.data?.ok) {
      setWorkspaces(wsRes.data.workspaces ?? []);
    }
    if (roomRes.ok && roomRes.data?.ok) {
      const list = roomRes.data.rooms ?? [];
      setRooms(list);
      const foundLobby = list.find((r) => !r.archived && isLobbyRoom(r));
      if (foundLobby && activeRoomIdRef.current === LOBBY_FALLBACK.id) {
        setActiveRoomId(foundLobby.id);
      }
    }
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
        next[r.msgId] = r.deliveries;
        changed = true;
      }
      return changed ? next : prev;
    });
  }, []);

  const loadRoomContent = useCallback(
    async (roomId: string, opts?: { silent?: boolean }) => {
      if (!opts?.silent) setMsgLoading(true);
      try {
        const [memRes, msgRes] = await Promise.all([
          fetchOfficeV2RoomMembers(roomId),
          fetchOfficeV2RoomMessages(roomId, { limit: 60 }),
        ]);
        if (roomId !== activeRoomIdRef.current) return;
        if (memRes.ok && memRes.data?.ok) {
          setRoomMembers(memRes.data.members ?? []);
          setMembersLoadedRoom(roomId);
        }
        if (msgRes.ok && msgRes.data?.ok) {
          const items = msgRes.data.items ?? [];
          setRoomMessages(items);
          setRoomHasMore(Boolean(msgRes.data.hasMore));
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
      }
    },
    [loadDeliveriesForMessages],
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

  // Initial load
  useEffect(() => {
    void loadDirectory();
  }, [loadDirectory]);

  // Load room content when room changes
  useEffect(() => {
    if (archiveMode) {
      void loadArchive();
      return;
    }
    setFilterMemberId(null);
    setUnreadBottomBadge(0);
    setUnreadByRoom((prev) => (prev[activeRoom.id] ? { ...prev, [activeRoom.id]: 0 } : prev));
    void loadRoomContent(activeRoom.id);
    // Scroll to bottom on room switch
    window.requestAnimationFrame(() => {
      const el = chatScrollRef.current;
      if (el) {
        el.scrollTop = el.scrollHeight;
        atBottomRef.current = true;
      }
    });
  }, [activeRoom.id, archiveMode, loadRoomContent, loadArchive]);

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
      unsub = subscribeOfficeV2Events(onEvent, {
        ...(ticket ? { ticket } : {}),
        onOpen: () => {
          if (!disposed) setSseConnected(true);
        },
        onError: () => {
          if (!disposed) setSseConnected(false);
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
  }, [draft]);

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
        const hasBound = Boolean(currentSessionId && ws.sessions.some((s) => s.sessionId === currentSessionId));
        if (idx === 0 || hasBound) initExpanded[ws.path] = true;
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
    setExtPurpose('garden');
    void loadMemberWorkspaces(slot.agentId, slot.activeSessionId);
    if (mode === 'ext_sync') {
      void loadExtBindings(slot.agentId);
    }
  };

  const filteredBindWorkspaces = useMemo(() => {
    const q = bindSearch.trim().toLowerCase();
    if (!q) return bindWorkspaces;
    return bindWorkspaces
      .map((ws) => {
        const wsMatch = ws.name.toLowerCase().includes(q) || ws.path.toLowerCase().includes(q);
        const sessions = wsMatch
          ? ws.sessions
          : ws.sessions.filter(
              (s) => s.title.toLowerCase().includes(q) || s.sessionId.toLowerCase().includes(q),
            );
        return { ...ws, sessions };
      })
      .filter((ws) => ws.sessions.length > 0);
  }, [bindSearch, bindWorkspaces]);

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
        onNotify(res.error || '登记失败');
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
      onNotify(`已登记 ${normalizeRoomName(res.data.room?.name || path)}`);
    } finally {
      setAddWsBusy(false);
    }
  };

  const handleArchiveRoom = async (room: OfficeV2Room) => {
    const res = await archiveOfficeV2Room(room.id);
    if (res.status === 403 || res.data?.code === 'OFFICE_LOBBY_PROTECTED') {
      onNotify('大厅受保护');
      return;
    }
    if (!res.ok) {
      onNotify(res.data?.message || res.error || '归档失败');
      return;
    }
    onNotify(`已归档 ${normalizeRoomName(room.name)}`);
    if (activeRoomId === room.id) {
      setActiveRoomId(lobbyRoom.id);
    }
    await loadDirectory();
  };

  const handleJoinSlot = async (slot: SlotRow) => {
    if (slot.roomMember || membersLoadedRoom !== activeRoom.id) return;
    const id = activeRoom.id;
    const res = await upsertOfficeV2RoomMember(id,{agent_id:slot.agentId,kind:slot.kind,wake_mode:'auto'});
    if (!res.ok || !res.data?.ok) {onNotify(res.error || '加入房间失败');return;}
    onNotify(`已加入 ${slot.name}`);
    if (activeRoomIdRef.current===id) await loadRoomContent(id,{silent:true});
  };

  const handleRoomWake = async (slot: SlotRow) => {
    if (!slot.roomMember || sendingRef.current || (slot.kind==='local' && !slot.activeSessionId)) return;
    sendingRef.current=true;
    const id=activeRoom.id;
    try {
      const res=await sendOfficeV2RoomMessage(id,{
        from_agent:'boss',body:'请查看当前房间的未读消息。',mentions:[slot.agentId],reply_policy:'none',request_id:makeRequestId(),
      });
      onNotify(res.ok && res.data?.ok ? '唤醒请求已入账（送达状态见消息）' : (res.error || '唤醒入账失败'));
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
  const handleHandoverSelect = async (slot: SlotRow, newSessionId: string) => {
    if (!newSessionId || bindingSessionId || !slot.roomMember || slot.kind !== 'local') return;
    const expectedOldSession = slot.activeSessionId ?? '';
    setBindingSessionId(newSessionId);
    try {
      const beginRes = await officeV2RoomHandover(activeRoom.id, {
        action: 'begin',
        agent_id: slot.agentId,
        expected_old_session: expectedOldSession,
      });
      if (!beginRes.ok || !beginRes.data?.ok || !beginRes.data.token) {
        onNotify(beginRes.error || '交接 begin 失败');
        return;
      }
      const token = beginRes.data.token;
      const finishRes = await officeV2RoomHandover(activeRoom.id, {
        action: 'finish',
        agent_id: slot.agentId,
        expected_old_session: expectedOldSession,
        token,
        new_session_id: newSessionId,
      });
      if (!finishRes.ok || !finishRes.data?.ok) {
        const cancelRes = await officeV2RoomHandover(activeRoom.id, {
          action: 'cancel',
          agent_id: slot.agentId,
          expected_old_session: expectedOldSession,
          token,
        });
        if (cancelRes.ok && cancelRes.data?.ok) {
          onNotify('交接失败，已回滚');
        } else {
          onNotify('交接失败，回滚失败，请点恢复');
        }
        return;
      }
      onNotify(`已交接 ${slot.name}`);
      closePicker();
      await loadRoomContent(activeRoom.id, { silent: true });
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
      onNotify(`已取消交接 ${slot.name}`);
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
    if (recipients.length === 0) return '@不唤醒';
    if (recipients.includes('all')) return '@全体';
    return recipients
      .map((id) => `@${slotById.get(id)?.name ?? id}`)
      .join(' ');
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
    if (recipients.some(id=>id!=='all' && !roomMembers.some(m=>m.agent_id===id))) {
      onNotify('所选成员尚未加入本群，请重新选择');return;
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
    setRecipientMenuOpen(false);
    setSendPulse(true);
    if (sendPulseTimerRef.current != null) window.clearTimeout(sendPulseTimerRef.current);
    sendPulseTimerRef.current = window.setTimeout(() => setSendPulse(false), 320);

    try {
      const res = await sendOfficeV2RoomMessage(roomId, {
        from_agent: 'boss',
        body: body || '[图片]',
        mentions,
        reply_policy: replyPolicy,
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
      if (activeRoomIdRef.current!==roomId) return;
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
            if (cur) cur.scrollTop += Math.max(0, cur.scrollHeight - prevHeight);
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
          const sender = slotById.get(m.from_agent)?.name ?? m.from_agent;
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
    const el = msgRefs.current[msgId];
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightMsgId(msgId);
      window.setTimeout(() => setHighlightMsgId((cur) => (cur === msgId ? null : cur)), 1600);
    }
  }

  // ── Render ────────────────────────────────────────────────────────────────
  const hasGeminiBridge = useMemo(
    () => slots.some((s) => s.wakeMethods.some((w) => w.toLowerCase().includes('gemini_bridge') || w.toLowerCase().includes('bridge'))),
    [slots],
  );

  return (
    <div
      style={{
        position: 'fixed',
        top: 48,
        bottom: 0,
        left: 240,
        right: 16,
        zIndex: 'var(--z-page)',
        display: 'flex',
        gap: 12,
        pointerEvents: 'none',
      }}
    >
      {/* ── Left Column: Rooms ─────────────────────────────────────────────── */}
      {!roomsOpen ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8, pointerEvents: 'auto', flexShrink: 0 }}>
          <button
            type="button"
            className={entered ? 'glass-island enter-left' : 'glass-island'}
            onClick={() => setRoomsOpen(true)}
            style={{
              padding: '9px 12px',
              borderRadius: 'var(--radius-pill)',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12.5,
            }}
          >
            <PanelLeftOpen size={14} />
            <span>房间</span>
          </button>
        </div>
      ) : (
        <aside
          className={entered ? 'glass-island enter-left' : 'glass-island'}
          style={{
            width: 204,
            flexShrink: 0,
            marginBottom: 16,
            padding: 12,
            display: 'flex',
            flexDirection: 'column',
            gap: 8,
            pointerEvents: 'auto',
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', padding: '0 2px' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <span style={{ fontWeight: 600, fontSize: 13 }}>房间</span>
              <span
                className={`status-dot ${sseConnected ? 'online' : ''}`}
                title={sseConnected ? '实时' : '轮询'}
                style={{ width: 6, height: 6 }}
              />
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 2 }}>
              <button
                type="button"
                className="icon-btn"
                title="登记工作区"
                onClick={() => setAddWsOpen(true)}
                style={{ width: 24, height: 24 }}
              >
                <Plus size={13} />
              </button>
              <button
                type="button"
                className="icon-btn"
                title="收起"
                onClick={() => setRoomsOpen(false)}
                style={{ width: 24, height: 24 }}
              >
                <PanelLeftClose size={13} />
              </button>
            </div>
          </div>

          <div style={{ flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 4 }}>
            {/* Pinned #大厅 */}
            {(() => {
              const selected = !archiveMode && activeRoom.id === lobbyRoom.id;
              const unread = unreadByRoom[lobbyRoom.id] ?? 0;
              return (
                <button
                  type="button"
                  key={lobbyRoom.id}
                  className={selected ? 'nav-item-btn active' : 'nav-item-btn'}
                  onClick={() => {
                    setArchiveMode(false);
                    setActiveRoomId(lobbyRoom.id);
                  }}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 6,
                    padding: '7px 9px',
                    borderRadius: 'var(--radius-control)',
                    fontSize: 12.5,
                  }}
                >
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                    <Hash size={13} color={selected ? 'var(--accent-blue)' : 'var(--text-muted)'} />
                    <span style={{ fontWeight: selected ? 600 : 500, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                      大厅
                    </span>
                  </span>
                  {unread > 0 && (
                    <span
                      className="mono"
                      style={{
                        fontSize: 10.5,
                        padding: '1px 6px',
                        borderRadius: 'var(--radius-pill)',
                        background: 'var(--accent-blue-soft)',
                        color: 'var(--accent-blue)',
                        fontWeight: 600,
                      }}
                    >
                      {unread}
                    </span>
                  )}
                </button>
              );
            })()}

            {workspaceRooms.length > 0 && <div className="hairline" style={{ margin: '4px 2px' }} />}

            {workspaceRooms.map((room) => {
              const selected = !archiveMode && activeRoom.id === room.id;
              const unread = unreadByRoom[room.id] ?? 0;
              const ws = workspaceById.get(room.workspace_id);
              const label = normalizeRoomName(room.name);
              return (
                <div
                  key={room.id}
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 4,
                    borderRadius: 'var(--radius-control)',
                    background: selected ? 'var(--bg-active)' : 'transparent',
                  }}
                >
                  <button
                    type="button"
                    onClick={() => {
                      setArchiveMode(false);
                      setActiveRoomId(room.id);
                    }}
                    title={ws?.path || label}
                    style={{
                      flex: 1,
                      minWidth: 0,
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 6,
                      padding: '7px 8px',
                      background: 'transparent',
                      border: 'none',
                      color: selected ? 'var(--text-primary)' : 'var(--text-secondary)',
                      fontSize: 12.5,
                      textAlign: 'left',
                      cursor: 'pointer',
                    }}
                  >
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                      <Hash size={12} color={selected ? 'var(--accent-blue)' : 'var(--text-muted)'} />
                      <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                        {label}
                      </span>
                    </span>
                    {unread > 0 && (
                      <span
                        className="mono"
                        style={{
                          fontSize: 10.5,
                          padding: '1px 6px',
                          borderRadius: 'var(--radius-pill)',
                          background: 'var(--accent-blue-soft)',
                          color: 'var(--accent-blue)',
                          fontWeight: 600,
                          flexShrink: 0,
                        }}
                      >
                        {unread}
                      </span>
                    )}
                  </button>
                  <button
                    type="button"
                    className="icon-btn"
                    title="归档"
                    onClick={() => void handleArchiveRoom(room)}
                    style={{ width: 22, height: 22, flexShrink: 0, opacity: 0.65 }}
                  >
                    <Archive size={11} />
                  </button>
                </div>
              );
            })}
          </div>

          <div className="hairline" />

          {/* Bottom Toggle: 旧账本 · 只读 */}
          <button
            type="button"
            className={archiveMode ? 'composer-chip active' : 'composer-chip'}
            onClick={() => setArchiveMode((v) => !v)}
            style={{
              width: '100%',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '7px 10px',
              borderRadius: 'var(--radius-control)',
              fontSize: 12,
              background: archiveMode ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
              border: archiveMode
                ? '1px solid color-mix(in srgb, var(--accent-blue) 42%, transparent)'
                : '1px solid var(--hairline)',
              color: archiveMode ? 'var(--accent-blue)' : 'var(--text-secondary)',
            }}
          >
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <History size={13} />
              <span>旧账本 · 只读</span>
            </span>
          </button>
        </aside>
      )}

      {/* ── Center Column: Pure Message Stream ─────────────────────────────── */}
      <div
        style={{
          flex: 1,
          minWidth: 0,
          display: 'flex',
          flexDirection: 'column',
          alignItems: 'center',
          position: 'relative',
          pointerEvents: 'none',
        }}
      >
        <div
          style={{
            width: '100%',
            maxWidth: 760,
            height: '100%',
            display: 'flex',
            flexDirection: 'column',
            position: 'relative',
            pointerEvents: 'auto',
          }}
        >
          {/* Minimal Stream Header Pill */}
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '0 6px 8px',
              flexShrink: 0,
            }}
          >
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 7, minWidth: 0 }}>
              <span
                className="glass-island"
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 6,
                  padding: '4px 12px',
                  borderRadius: 'var(--radius-pill)',
                  fontSize: 12.5,
                  fontWeight: 600,
                }}
              >
                {archiveMode ? (
                  <>
                    <History size={12} color="var(--accent-blue)" />
                    <span>旧账本 · 只读</span>
                  </>
                ) : (
                  <>
                    <Hash size={12} color="var(--accent-blue)" />
                    <span>{isLobbyRoom(activeRoom) ? '大厅' : normalizeRoomName(activeRoom.name)}</span>
                  </>
                )}
              </span>
              {filterMemberId && !archiveMode && (
                <button
                  type="button"
                  className="glass-island"
                  onClick={() => setFilterMemberId(null)}
                  style={{
                    padding: '3px 10px',
                    borderRadius: 'var(--radius-pill)',
                    fontSize: 11.5,
                    color: 'var(--accent-blue)',
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 4,
                  }}
                >
                  <span>{slotById.get(filterMemberId)?.name ?? filterMemberId}</span>
                  <X size={11} />
                </button>
              )}
            </div>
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
              style={{ width: 28, height: 28 }}
            >
              <RefreshCw size={13} className={msgLoading || archiveLoading ? 'uc-spin' : undefined} />
            </button>
          </div>

          {/* Scrollable Message Stream */}
          <main
            ref={chatScrollRef}
            onScroll={handleChatScroll}
            className="chat-scroll-hidden edge-fade"
            style={{
              flex: 1,
              overflowY: 'auto',
              padding: '8px 12px 132px',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              WebkitMaskImage:
                'linear-gradient(to bottom, transparent 0px, black 18px, black calc(100% - 134px), transparent calc(100% - 82px))',
              maskImage:
                'linear-gradient(to bottom, transparent 0px, black 18px, black calc(100% - 134px), transparent calc(100% - 82px))',
            }}
          >
            <div style={{ marginTop: 'auto' }} />

            {!archiveMode && roomHasMore && (
              <div style={{ display: 'flex', justifyContent: 'center', opacity: nearTop || loadingOlder ? 1 : 0.7 }}>
                <button
                  type="button"
                  className="glass-island-strong"
                  disabled={loadingOlder}
                  onClick={() => void handleLoadOlder()}
                  style={{
                    padding: '5px 14px',
                    borderRadius: 'var(--radius-pill)',
                    fontSize: 11.5,
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                  }}
                >
                  {loadingOlder ? <Loader2 size={12} className="uc-spin" /> : <ArrowUp size={12} />}
                  <span>更早</span>
                </button>
              </div>
            )}

            {archiveMode ? (
              parsedArchive.length === 0 ? (
                <div style={{ textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5, padding: '24px 0' }}>
                  {archiveLoading ? '加载中…' : archiveConfigured ? '无记录' : '无旧账本'}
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
                      className="bubble-row"
                      style={{
                        display: 'flex',
                        flexDirection: mine ? 'row-reverse' : 'row',
                        alignItems: 'flex-start',
                        gap: 10,
                      }}
                    >
                      <div
                        style={{
                          width: 30,
                          height: 30,
                          borderRadius: '50%',
                          flexShrink: 0,
                          marginTop: 18,
                          overflow: 'hidden',
                          background: mine ? 'var(--surface-avatar-boss)' : 'var(--surface-avatar)',
                          border: '1px solid var(--border-glass)',
                          display: 'grid',
                          placeItems: 'center',
                          fontSize: 12,
                        }}
                      >
                        {avatarUrl ? (
                          <img src={avatarUrl} alt={displayName} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                        ) : (
                          avatarChar
                        )}
                      </div>
                      <div
                        style={{
                          display: 'flex',
                          flexDirection: 'column',
                          alignItems: mine ? 'flex-end' : 'flex-start',
                          gap: 4,
                          maxWidth: '78%',
                        }}
                      >
                        <div style={{ display: 'flex', alignItems: 'center', gap: 6, padding: '0 4px', fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          <span>{displayName}</span>
                          <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                            {m.time}
                          </span>
                          <span
                            style={{
                              fontSize: 10,
                              padding: '1px 6px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'var(--surface-chip)',
                              color: 'var(--text-muted)',
                            }}
                          >
                            只读
                          </span>
                        </div>
                        <div
                          className="bubble-card bubble-selectable"
                          style={{
                            padding: '9px 14px',
                            borderRadius: 'var(--radius-card)',
                            background: mine ? 'var(--bg-bubble-mine)' : 'var(--bg-bubble)',
                            border: highlighted ? '1px solid var(--accent-blue)' : '1px solid var(--border-bubble)',
                            whiteSpace: 'pre-wrap',
                            overflowWrap: 'anywhere',
                            lineHeight: 1.6,
                          }}
                        >
                          {m.body && <div>{m.body}</div>}
                          {m.images.length > 0 && (
                            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginTop: m.body ? 8 : 0 }}>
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
              <div style={{ textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5, padding: '24px 0' }}>
                {msgLoading ? '加载中…' : '无消息'}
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
                const targetLabels = (m.mentions ?? [])
                  .filter((t) => t && t !== 'all' && t !== '@all')
                  .map((id) => (isBossSender(id) ? bossName : (slotById.get(id)?.name ?? id)));
                const msgDeliveries = deliveriesByMsgId[m.id] ?? [];
                const showDeliveryCapsule = mine || msgDeliveries.length > 0;
                const bucket = summarizeDeliveries(msgDeliveries);
                const bucketMeta = DELIVERY_BUCKET_META[bucket];
                const policyTag = REPLY_POLICY_OPTIONS.find((p) => p.value === m.reply_policy)?.label;
                const deliveryExpanded = expandedDeliveryMsgId === m.id;

                return (
                  <div
                    key={m.id}
                    ref={(el) => {
                      msgRefs.current[m.id] = el;
                    }}
                    className="bubble-row"
                    style={{
                      display: 'flex',
                      flexDirection: mine ? 'row-reverse' : 'row',
                      alignItems: 'flex-start',
                      gap: 10,
                    }}
                  >
                    <button
                      type="button"
                      onClick={() => {
                        if (mine) {
                          if (!bossAvatarFromGitHub) openAvatarPicker('boss');
                        } else if (slot?.legacyMember) {
                          openAvatarPicker(slot.agentId);
                        }
                      }}
                      style={{
                        width: 30,
                        height: 30,
                        borderRadius: '50%',
                        flexShrink: 0,
                        marginTop: 18,
                        padding: 0,
                        overflow: 'hidden',
                        position: 'relative',
                        background: mine ? 'var(--surface-avatar-boss)' : 'var(--surface-avatar)',
                        border: mine ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                        display: 'grid',
                        placeItems: 'center',
                        fontSize: 12,
                        cursor: canChangeAvatar ? 'pointer' : 'default',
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
                          style={{
                            position: 'absolute',
                            inset: 0,
                            width: '100%',
                            height: '100%',
                            objectFit: 'cover',
                          }}
                        />
                      )}
                    </button>

                    <div
                      style={{
                        display: 'flex',
                        flexDirection: 'column',
                        alignItems: mine ? 'flex-end' : 'flex-start',
                        gap: 4,
                        maxWidth: '78%',
                      }}
                    >
                      <div
                        style={{
                          display: 'flex',
                          flexWrap: 'wrap',
                          alignItems: 'center',
                          gap: '4px 7px',
                          padding: '0 4px',
                          fontSize: 11.5,
                          color: 'var(--text-secondary)',
                        }}
                      >
                        <span>{displayName}</span>
                        {targetLabels.map((name, ti) => (
                          <span
                            key={`${name}-${ti}`}
                            style={{
                              fontSize: 10.5,
                              padding: '1px 6px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'var(--surface-chip)',
                              border: '1px solid var(--border-glass)',
                              color: 'var(--accent-blue)',
                            }}
                          >
                            @{name}
                          </span>
                        ))}
                        {policyTag && m.reply_policy !== 'needed' && (
                          <span
                            style={{
                              fontSize: 10,
                              padding: '1px 6px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'var(--surface-subtle)',
                              border: '1px solid var(--hairline)',
                              color: 'var(--text-muted)',
                            }}
                          >
                            {policyTag}
                          </span>
                        )}
                        <span className="mono bubble-hover-meta" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                          {formatClockTime(m.created_at)}
                        </span>
                        {showDeliveryCapsule && (
                          <button
                            type="button"
                            onClick={() =>
                              setExpandedDeliveryMsgId((cur) => (cur === m.id ? null : m.id))
                            }
                            style={{
                              fontSize: 10,
                              padding: '1px 7px',
                              borderRadius: 'var(--radius-pill)',
                              color: bucketMeta.color,
                              background: bucketMeta.bg,
                              border: `1px solid ${bucketMeta.border}`,
                              cursor: 'pointer',
                              lineHeight: 1.4,
                            }}
                          >
                            {bucketMeta.label}
                            {msgDeliveries.length > 0 ? ` ${msgDeliveries.length}` : ''}
                          </button>
                        )}
                      </div>

                      {deliveryExpanded && msgDeliveries.length > 0 && (
                        <div
                          style={{
                            display: 'flex',
                            flexWrap: 'wrap',
                            gap: 4,
                            padding: '2px 4px',
                          }}
                        >
                          {msgDeliveries.map((d) => {
                            const bucket = mapDeliveryBucket(d.status);
                            const b = DELIVERY_BUCKET_META[bucket];
                            const canRecheck = bucket === 'in_flight' ||
                              (d.status === 'unknown' && d.driver === 'plugin-http' && d.detail.startsWith('http-timeout:'));
                            const busyRecheck = recheckingDeliveryId === d.delivery_id;
                            return canRecheck ? (
                              <button
                                key={`${d.agent_id}-${d.delivery_id}`}
                                type="button"
                                className="mono"
                                disabled={busyRecheck}
                                title="只读核对送达状态（不重发）"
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
                                  fontSize: 10,
                                  padding: '2px 6px',
                                  borderRadius: 'var(--radius-pill)',
                                  color: b.color,
                                  background: b.bg,
                                  border: `1px solid ${b.border}`,
                                  display: 'inline-flex',
                                  alignItems: 'center',
                                  gap: 4,
                                  cursor: busyRecheck ? 'default' : 'pointer',
                                }}
                              >
                                <span>{slotById.get(d.agent_id)?.name ?? d.agent_id} · {b.label}</span>
                                <RefreshCw size={9} className={busyRecheck ? 'uc-spin' : undefined} />
                              </button>
                            ) : (
                              <span
                                key={`${d.agent_id}-${d.delivery_id}`}
                                className="mono"
                                style={{
                                  fontSize: 10,
                                  padding: '2px 6px',
                                  borderRadius: 'var(--radius-pill)',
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
                      )}

                      <div
                        className="bubble-card"
                        style={{
                          position: 'relative',
                          width: 'fit-content',
                          maxWidth: '100%',
                          padding: '9px 14px',
                          borderRadius: 'var(--radius-card)',
                          background: mine ? 'var(--bg-bubble-mine)' : 'var(--bg-bubble)',
                          border: highlighted
                            ? '1px solid var(--accent-blue)'
                            : mine
                              ? '1px solid var(--border-bubble-mine)'
                              : '1px solid var(--border-bubble)',
                          backdropFilter: 'blur(20px)',
                          boxShadow: highlighted
                            ? '0 0 24px color-mix(in srgb, var(--accent-blue) 28%, transparent)'
                            : 'var(--shadow-bubble)',
                          whiteSpace: 'pre-wrap',
                          overflowWrap: 'anywhere',
                          lineHeight: 1.65,
                        }}
                      >
                        {(() => {
                          const clean = m.body.replace(/\n?\[附件MD:\s*[^\]]+\]/g, '').trim();
                          const { shortText, overflowMd, effectiveCount } = splitBubbleText(clean, 60);
                          const attachedMd = extractAttachedMdPath(m.body);
                          const mdRefs = extractMdFileRefs(m.body);
                          return (
                            <>
                              {shortText && <div className="bubble-selectable">{shortText}</div>}
                              {images.length > 0 && (
                                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginTop: shortText ? 8 : 0 }}>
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
                                <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 8 }}>
                                  {(overflowMd || attachedMd) && (
                                    <button
                                      type="button"
                                      className="composer-chip"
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
                                      style={{
                                        display: 'flex',
                                        alignItems: 'center',
                                        justifyContent: 'space-between',
                                        gap: 10,
                                        padding: '7px 10px',
                                        borderRadius: 'var(--radius-control)',
                                        background: 'var(--surface-chip)',
                                        border: '1px solid var(--border-glass)',
                                        fontSize: 12,
                                        minWidth: 180,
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
                                      className="composer-chip"
                                      onClick={async () => {
                                        const disk = await readOfficeMd(ref.path);
                                        setMdReader({
                                          title: ref.name,
                                          subtitle: ref.path,
                                          content: disk || ref.path,
                                          filePath: ref.path,
                                        });
                                      }}
                                      style={{
                                        display: 'flex',
                                        alignItems: 'center',
                                        gap: 6,
                                        padding: '5px 9px',
                                        borderRadius: 'var(--radius-control)',
                                        background: 'var(--surface-subtle)',
                                        border: '1px solid var(--border-glass)',
                                        fontSize: 11.5,
                                        color: 'var(--text-secondary)',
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

                        <div
                          className="bubble-hover-meta"
                          style={{
                            position: 'absolute',
                            top: '50%',
                            transform: 'translateY(-50%)',
                            ...(mine ? { right: 'calc(100% + 8px)' } : { left: 'calc(100% + 8px)' }),
                            display: 'flex',
                            alignItems: 'center',
                            gap: 4,
                          }}
                        >
                          <button
                            type="button"
                            className="icon-btn"
                            style={{ width: 26, height: 26 }}
                            title="引用"
                            onClick={() => {
                              setReplyToMsg(m);
                              if (!mine && m.from_agent) setRecipients([m.from_agent]);
                              window.requestAnimationFrame(() => composerRef.current?.focus());
                            }}
                          >
                            <CornerUpLeft size={12} />
                          </button>
                          <button
                            type="button"
                            className="icon-btn"
                            style={{ width: 26, height: 26 }}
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
                            <Copy size={12} />
                          </button>
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })
            )}
            <div ref={listEndRef} />
          </main>

          {/* Unread Jump Pill */}
          {unreadBottomBadge > 0 && !archiveMode && (
            <div
              style={{
                position: 'absolute',
                bottom: 124,
                left: 0,
                right: 0,
                display: 'flex',
                justifyContent: 'center',
                pointerEvents: 'none',
                zIndex: 'var(--z-page-float)',
              }}
            >
              <button
                type="button"
                className="glass-island-strong enter-pop"
                onClick={() => scrollToBottom('smooth')}
                style={{
                  pointerEvents: 'auto',
                  padding: '5px 14px',
                  borderRadius: 'var(--radius-pill)',
                  fontSize: 12,
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 5,
                }}
              >
                <ArrowDown size={12} />
                <span>{unreadBottomBadge} 新消息</span>
              </button>
            </div>
          )}

          {/* Bottom Composer Island */}
          <div
            style={{
              position: 'absolute',
              bottom: 16,
              left: 0,
              right: 0,
              zIndex: 'var(--z-page-overlay)',
            }}
          >
            <div
              className={`glass-island office-composer-island${sendPulse ? ' is-send-pulse' : ''}`}
              onDragOver={(e) => {
                e.preventDefault();
                if (!archiveMode && !composerDragOver) setComposerDragOver(true);
              }}
              onDragLeave={() => setComposerDragOver(false)}
              onDrop={handleComposerDrop}
              style={{
                padding: '11px 14px 10px',
                display: 'flex',
                flexDirection: 'column',
                gap: 8,
                opacity: archiveMode ? 0.72 : 1,
                borderColor: composerDragOver ? 'var(--accent-blue)' : undefined,
              }}
            >
              {pendingImages.length > 0 && !archiveMode && (
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                  {pendingImages.map((img, idx) => (
                    <div
                      key={`${img.path}-${idx}`}
                      style={{
                        position: 'relative',
                        width: 52,
                        height: 52,
                        borderRadius: 'var(--radius-control)',
                        overflow: 'hidden',
                        border: '1px solid var(--border-glass)',
                        background: 'var(--surface-input)',
                      }}
                    >
                      {img.dataUrl ? (
                        <img src={img.dataUrl} alt={img.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                      ) : (
                        <div style={{ width: '100%', height: '100%', display: 'grid', placeItems: 'center', fontSize: 10 }}>
                          {img.name}
                        </div>
                      )}
                      <button
                        type="button"
                        onClick={() => setPendingImages((prev) => prev.filter((_, i) => i !== idx))}
                        style={{
                          position: 'absolute',
                          top: 2,
                          right: 2,
                          width: 16,
                          height: 16,
                          borderRadius: '50%',
                          background: 'rgba(10,10,11,0.8)',
                          border: '1px solid var(--border-strong)',
                          color: '#fff',
                          display: 'grid',
                          placeItems: 'center',
                        }}
                      >
                        <X size={9} />
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {replyToMsg && !archiveMode && (
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 8,
                    padding: '4px 9px',
                    borderRadius: 'var(--radius-sm)',
                    background: 'var(--surface-input)',
                    fontSize: 11.5,
                    color: 'var(--text-secondary)',
                  }}
                >
                  <span style={{ minWidth: 0, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {slotById.get(replyToMsg.from_agent)?.name ?? replyToMsg.from_agent}: {replyToMsg.body}
                  </span>
                  <button
                    type="button"
                    className="icon-btn"
                    style={{ width: 18, height: 18 }}
                    onClick={() => setReplyToMsg(null)}
                  >
                    <X size={11} />
                  </button>
                </div>
              )}

              <textarea
                ref={composerRef}
                className="office-composer-textarea"
                rows={1}
                disabled={archiveMode}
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
                placeholder={archiveMode ? '旧账本 · 只读' : '发消息…'}
                style={{
                  width: '100%',
                  resize: 'none',
                  background: 'transparent',
                  border: 'none',
                  color: 'var(--text-primary)',
                  fontSize: 13.5,
                  lineHeight: 1.5,
                  minHeight: 24,
                  maxHeight: 180,
                }}
              />

              <div
                ref={recipientWrapRef}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 8,
                  position: 'relative',
                  flexWrap: 'wrap',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <button
                    type="button"
                    className="composer-chip"
                    disabled={archiveMode}
                    onClick={() => setRecipientMenuOpen((v) => !v)}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 4,
                      padding: '4px 10px',
                      borderRadius: 'var(--radius-pill)',
                      background: recipientMenuOpen ? 'var(--surface-chip-active)' : 'var(--surface-chip)',
                      border: '1px solid var(--border-glass)',
                      fontSize: 11.5,
                    }}
                  >
                    <span>{recipientLabel}</span>
                    <ChevronDown size={11} />
                  </button>

                  {/* Quick replyPolicy Toggle */}
                  <div
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      padding: 2,
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-subtle)',
                      border: '1px solid var(--hairline)',
                    }}
                  >
                    {REPLY_POLICY_OPTIONS.map((opt) => {
                      const active = replyPolicy === opt.value;
                      return (
                        <button
                          type="button"
                          key={opt.value}
                          disabled={archiveMode}
                          onClick={() => setReplyPolicy(opt.value)}
                          style={{
                            padding: '2px 8px',
                            borderRadius: 'var(--radius-pill)',
                            border: 'none',
                            fontSize: 11,
                            background: active ? 'var(--accent-blue-soft)' : 'transparent',
                            color: active ? 'var(--accent-blue)' : 'var(--text-muted)',
                            fontWeight: active ? 600 : 400,
                            cursor: archiveMode ? 'default' : 'pointer',
                          }}
                        >
                          {opt.label}
                        </button>
                      );
                    })}
                  </div>

                  <button
                    type="button"
                    className="composer-chip"
                    disabled={archiveMode}
                    onClick={() => imageInputRef.current?.click()}
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 4,
                      padding: '4px 9px',
                      borderRadius: 'var(--radius-pill)',
                      background: pendingImages.length > 0 ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                      border: '1px solid var(--border-glass)',
                      fontSize: 11.5,
                    }}
                  >
                    <ImagePlus size={12} />
                    <span>{pendingImages.length > 0 ? `${pendingImages.length}` : '图片'}</span>
                  </button>
                </div>

                <button
                  type="button"
                  className="composer-chip"
                  disabled={archiveMode || sending || (!draft.trim() && pendingImages.length === 0)}
                  onClick={() => void handleSend()}
                  style={{
                    width: 30,
                    height: 30,
                    borderRadius: '50%',
                    background:
                      !archiveMode && (draft.trim() || pendingImages.length > 0)
                        ? 'var(--btn-solid-bg)'
                        : 'var(--btn-disabled-bg)',
                    color:
                      !archiveMode && (draft.trim() || pendingImages.length > 0)
                        ? 'var(--btn-solid-fg)'
                        : 'var(--btn-disabled-fg)',
                    display: 'grid',
                    placeItems: 'center',
                  }}
                >
                  {sending ? <Loader2 size={14} className="uc-spin" /> : <ArrowUp size={15} strokeWidth={2.4} />}
                </button>

                {recipientMenuOpen && !archiveMode && (
                  <div
                    className="glass-island-strong popover-up"
                    style={{
                      position: 'absolute',
                      left: 0,
                      bottom: 'calc(100% + 10px)',
                      width: 210,
                      padding: 6,
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                      zIndex: 'var(--z-dropdown)',
                    }}
                  >
                    {[
                      { id: 'all', name: '全体', short: '全', online: true },
                      ...slots.filter(s=>s.roomMember!==null).map((s) => ({ id: s.agentId, name: s.name, short: s.short, online: s.online })),
                    ].map((opt) => {
                      const checked = recipients.includes(opt.id);
                      return (
                        <button
                          type="button"
                          key={opt.id}
                          className="composer-chip"
                          onClick={() => toggleRecipient(opt.id)}
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            padding: '6px 8px',
                            borderRadius: 'var(--radius-control)',
                            background: checked ? 'var(--bg-active)' : 'transparent',
                            fontSize: 12,
                          }}
                        >
                          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                            <span
                              style={{
                                width: 18,
                                height: 18,
                                borderRadius: '50%',
                                background: 'var(--surface-avatar)',
                                display: 'grid',
                                placeItems: 'center',
                                fontSize: 10,
                              }}
                            >
                              {opt.short}
                            </span>
                            <span>@{opt.name}</span>
                          </span>
                          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                            <span className={`status-dot ${opt.online ? 'online' : ''}`} />
                            {checked && <Check size={12} color="var(--accent-blue)" />}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* ── Right Column: 坑位 / 搜索 ONLY ─────────────────────────────────── */}
      {!inspectorOpen ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8, pointerEvents: 'auto', flexShrink: 0 }}>
          <button
            type="button"
            className={entered ? 'glass-island enter-right' : 'glass-island'}
            onClick={() => setInspectorOpen(true)}
            style={{
              padding: '9px 12px',
              borderRadius: 'var(--radius-pill)',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12.5,
            }}
          >
            <PanelRightOpen size={14} />
            <span>坑位</span>
          </button>
        </div>
      ) : (
        <aside
          className={entered ? 'glass-island enter-right' : 'glass-island'}
          style={{
            width: 280,
            flexShrink: 0,
            marginBottom: 16,
            overflowY: 'auto',
            padding: 12,
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
            pointerEvents: 'auto',
          }}
        >
          {/* Header with ONLY 2 tabs: 坑位 / 搜索 */}
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 6 }}>
            <div
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 2,
                padding: 2,
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
              }}
            >
              <button
                type="button"
                onClick={() => setInspectorMode('slots')}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  padding: '4px 10px',
                  borderRadius: 'var(--radius-pill)',
                  border: 'none',
                  fontSize: 12,
                  fontWeight: inspectorMode === 'slots' ? 600 : 400,
                  background: inspectorMode === 'slots' ? 'var(--accent-blue-soft)' : 'transparent',
                  color: inspectorMode === 'slots' ? 'var(--accent-blue)' : 'var(--text-secondary)',
                  cursor: 'pointer',
                }}
              >
                <Users size={12} />
                <span>坑位</span>
              </button>
              <button
                type="button"
                onClick={() => setInspectorMode('search')}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  padding: '4px 10px',
                  borderRadius: 'var(--radius-pill)',
                  border: 'none',
                  fontSize: 12,
                  fontWeight: inspectorMode === 'search' ? 600 : 400,
                  background: inspectorMode === 'search' ? 'var(--accent-blue-soft)' : 'transparent',
                  color: inspectorMode === 'search' ? 'var(--accent-blue)' : 'var(--text-secondary)',
                  cursor: 'pointer',
                }}
              >
                <Search size={12} />
                <span>搜索</span>
              </button>
            </div>
            <button
              type="button"
              className="icon-btn"
              title="收起"
              onClick={() => setInspectorOpen(false)}
              style={{ width: 24, height: 24 }}
            >
              <PanelRightClose size={13} />
            </button>
          </div>

          {inspectorMode === 'slots' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {/* Global compact status strip: dot_wake & gemini_bridge */}
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 6,
                  padding: '5px 8px',
                  borderRadius: 'var(--radius-sm)',
                  background: 'var(--surface-subtle)',
                  border: '1px solid var(--hairline)',
                  fontSize: 11,
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4, color: dotWakeEnabled ? 'var(--accent-green)' : 'var(--text-muted)' }}>
                    <Mail size={11} />
                    <span>dot_wake · {dotWakeEnabled ? '开' : '关'}</span>
                  </span>
                  {hasGeminiBridge && (
                    <span
                      style={{
                        padding: '0 5px',
                        borderRadius: 'var(--radius-pill)',
                        background: 'var(--accent-blue-soft)',
                        color: 'var(--accent-blue)',
                        fontSize: 10,
                      }}
                    >
                      gemini_bridge
                    </span>
                  )}
                </div>
                <button
                  type="button"
                  className="icon-btn"
                  style={{ width: 20, height: 20 }}
                  title="dot_wake"
                  onClick={onOpenDotWakeSettings}
                >
                  <Settings size={11} />
                </button>
              </div>

              {slots.length === 0 ? (
                <div style={{ fontSize: 12, color: 'var(--text-muted)', textAlign: 'center', padding: '16px 0' }}>
                  无成员
                </div>
              ) : (
                slots.map((slot) => {
                  const missingSession = slot.roomMember !== null && slot.kind === 'local' && !slot.activeSessionId;
                  const sample =
                    slot.kind === 'local' && slot.activeSessionId && contextSnapshots
                      ? contextSnapshots[slot.activeSessionId] ?? null
                      : null;
                  const editingNick = editingNickId === slot.agentId;
                  const isBusy = handoverBusyAgent === slot.agentId;

                  return (
                    <div
                      key={slot.agentId}
                      style={{
                        padding: '9px 10px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
                        border: slot.handoverInProgress
                          ? '1px solid color-mix(in srgb, var(--accent-blue) 45%, transparent)'
                          : '1px solid var(--hairline)',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 7,
                      }}
                    >
                      {/* Top Row: Avatar + Name + Online Dot + local/remote + ContextRing */}
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                        <button
                          type="button"
                          onClick={() => openAvatarPicker(slot.agentId)}
                          style={{
                            width: 30,
                            height: 30,
                            borderRadius: '50%',
                            overflow: 'hidden',
                            padding: 0,
                            flexShrink: 0,
                            background: 'var(--surface-avatar)',
                            border: '1px solid var(--border-glass)',
                            display: 'grid',
                            placeItems: 'center',
                            fontSize: 12,
                            fontWeight: 600,
                            cursor: 'pointer',
                            position: 'relative',
                          }}
                          title={slot.name}
                        >
                          {slot.avatarUrl ? (
                            <img src={slot.avatarUrl} alt={slot.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                          ) : (
                            slot.short
                          )}
                          <span
                            style={{
                              position: 'absolute',
                              inset: 0,
                              display: 'grid',
                              placeItems: 'center',
                              background: 'var(--backdrop-scrim-soft)',
                              opacity: 0,
                            }}
                          >
                            <Camera size={11} color="var(--accent-white)" />
                          </span>
                        </button>

                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 5, minWidth: 0 }}>
                            <span
                              className={`status-dot ${slot.online ? 'online' : ''}`}
                              style={{ width: 6, height: 6, flexShrink: 0 }}
                            />
                            {editingNick ? (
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
                                  padding: '1px 5px',
                                  borderRadius: 5,
                                  background: 'var(--surface-input)',
                                  border: '1px solid var(--accent-blue)',
                                  fontSize: 12,
                                }}
                              />
                            ) : (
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
                            )}
                            {!editingNick && (
                              <button
                                type="button"
                                className="icon-btn"
                                style={{ width: 18, height: 18, opacity: 0.6 }}
                                onClick={() => {
                                  setNickDraft(slot.name);
                                  setEditingNickId(slot.agentId);
                                }}
                              >
                                <Pencil size={10} />
                              </button>
                            )}
                          </div>

                          <div style={{ display: 'flex', alignItems: 'center', gap: 4, marginTop: 2, flexWrap: 'wrap' }}>
                            <span
                              className="mono"
                              style={{
                                fontSize: 10,
                                padding: '0 5px',
                                borderRadius: 'var(--radius-pill)',
                                background: slot.kind === 'local' ? 'var(--accent-blue-soft)' : 'var(--surface-chip)',
                                color: slot.kind === 'local' ? 'var(--accent-blue)' : 'var(--text-muted)',
                              }}
                            >
                              {slot.kind}
                            </span>
                            {!slot.roomMember && <span style={{fontSize:10,color:'var(--text-muted)'}}>未加入</span>}
                            {missingSession && (
                              <span
                                style={{
                                  fontSize: 10,
                                  padding: '0 5px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--accent-red-bg)',
                                  border: '1px solid var(--accent-red-border)',
                                  color: 'var(--accent-red)',
                                }}
                              >
                                缺会话
                              </span>
                            )}
                            {slot.handoverInProgress && (
                              <span
                                style={{
                                  fontSize: 10,
                                  padding: '0 5px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--accent-blue-soft)',
                                  color: 'var(--accent-blue)',
                                }}
                              >
                                交接中
                              </span>
                            )}
                          </div>
                        </div>

                        {/* ContextRing strictly ONLY for local members */}
                        {slot.roomMember && slot.kind === 'local' && (
                          <ContextRing
                            memberKind="local"
                            sessionKey={slot.activeSessionId}
                            sample={sample}
                            readFailed={contextReadFailed}
                            memberOffline={!slot.online}
                          />
                        )}
                      </div>

                      {/* Handover Session Bar */}
                      {slot.handoverInProgress && (
                        <div style={{ display: 'flex', gap: 5 }}>
                          <button
                            type="button"
                            className="ghost-btn"
                            disabled={isBusy}
                            style={{ flex: 1, fontSize: 11, padding: '3px 0' }}
                            onClick={() => void handleHandoverCancel(slot)}
                          >
                            取消交接
                          </button>
                          <button
                            type="button"
                            className="ghost-btn"
                            disabled={isBusy}
                            style={{ flex: 1, fontSize: 11, padding: '3px 0' }}
                            onClick={() => void handleHandoverRecover(slot)}
                          >
                            恢复
                          </button>
                        </div>
                      )}

                      {/* Compact Slot Actions */}
                      <div style={{ display: 'flex', alignItems: 'center', gap: 4, flexWrap: 'wrap' }}>
                        {!slot.roomMember ? (
                          <button type="button" className="ghost-btn" disabled={membersLoadedRoom!==activeRoom.id}
                            style={{flex:1,fontSize:11,padding:'3px 6px'}}
                            onClick={()=>void handleJoinSlot(slot)}><Plus size={10}/>加入本群</button>
                        ) : slot.kind==='local' ? (
                          <button type="button" className="ghost-btn"
                            style={{flex:1,fontSize:11,padding:'3px 6px'}}
                            onClick={()=>openSlotPicker(slot,'handover')}><Link2 size={10}/>交接</button>
                        ) : null}
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ fontSize: 11, padding: '3px 6px' }}
                          title="花园·媒体"
                          onClick={() => openSlotPicker(slot, 'ext_sync')}
                        >
                          外设
                        </button>
                        <button
                          type="button"
                          className="icon-btn"
                          style={{ width: 22, height: 22 }}
                          title="只看TA"
                          onClick={() =>
                            setFilterMemberId((cur) => (cur === slot.agentId ? null : slot.agentId))
                          }
                        >
                          <Filter
                            size={11}
                            color={filterMemberId === slot.agentId ? 'var(--accent-blue)' : undefined}
                          />
                        </button>
                        <button
                          type="button"
                          className="icon-btn"
                          style={{ width: 22, height: 22 }}
                          title="永久层"
                          onClick={() => onJumpMemberPermanent(slot.agentId)}
                        >
                          <BrainCircuit size={11} />
                        </button>
                        <button
                          type="button"
                          className="icon-btn"
                          style={{ width: 22, height: 22 }}
                          title="唤醒本群成员"
                          disabled={!slot.roomMember || (slot.kind==='local' && !slot.activeSessionId)}
                          onClick={() => void handleRoomWake(slot)}
                        >
                          <RotateCcw size={10} />
                        </button>
                        {slot.roomMember && (
                          <button
                            type="button"
                            className="icon-btn"
                            style={{ width: 22, height: 22 }}
                            title="移除"
                            onClick={() => void handleRemoveSlot(slot)}
                          >
                            <Trash2 size={10} />
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          )}

          {inspectorMode === 'search' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              <div style={{ position: 'relative', display: 'flex', alignItems: 'center' }}>
                <input
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="搜索…"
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
              <div style={{ display: 'flex', flexDirection: 'column', gap: 5 }}>
                {searchHits.length === 0 ? (
                  <div style={{ fontSize: 12, color: 'var(--text-muted)', textAlign: 'center', padding: '14px 0' }}>
                    无匹配
                  </div>
                ) : (
                  searchHits.map((hit) => (
                    <button
                      type="button"
                      key={hit.id}
                      className="composer-chip"
                      onClick={() => jumpToMessage(hit.id)}
                      style={{
                        textAlign: 'left',
                        padding: '7px 9px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
                        border: '1px solid var(--hairline)',
                      }}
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
        </aside>
      )}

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
              <span style={{ fontWeight: 600, fontSize: 13 }}>登记工作区</span>
              <button type="button" className="icon-btn" onClick={() => setAddWsOpen(false)}>
                <X size={14} />
              </button>
            </div>
            <input
              value={addWsName}
              onChange={(e) => setAddWsName(e.target.value)}
              placeholder="名称"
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
                placeholder="路径"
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
                选目录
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
                {addWsBusy ? '…' : '登记'}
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
                  <Copy size={12} />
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
      {pickerPresence.present && pickerPresence.value && (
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
                  {pickerPresence.value.name} · {pickerMode === 'handover' ? '交接会话' : '花园 ↔ 媒体'}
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
                  onClick={() => void loadMemberWorkspaces(pickerPresence.value!.agentId, pickerPresence.value!.activeSessionId)}
                >
                  <RefreshCw size={13} className={bindLoading ? 'uc-spin' : undefined} />
                </button>
                <button type="button" className="icon-btn" onClick={closePicker}>
                  <X size={14} />
                </button>
              </div>
            </div>

            <div className="hairline" />

            {/* Garden ↔ Media sync ONLY (office sync removed completely) */}
            {pickerMode === 'ext_sync' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span id="uc-sw-garden-media" style={{ fontSize: 12, fontWeight: 500, color: 'var(--text-secondary)' }}>
                    花园 ↔ 媒体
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
                      const id = pickerPresence.value!.agentId;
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
                placeholder="搜索…"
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
                  无会话
                </div>
              )}
              {filteredBindWorkspaces.map((ws) => {
                const isOpen = bindSearch.trim().length > 0 || Boolean(bindExpanded[ws.path]);
                return (
                  <div key={ws.path} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                    <button
                      type="button"
                      className="composer-chip"
                      onClick={() => setBindExpanded((prev) => ({ ...prev, [ws.path]: !isOpen }))}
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
                          {ws.sessions.map((s) => {
                            const activePurpose: NonOfficePurpose = gardenMediaSync ? 'garden' : extPurpose;
                            const isBound =
                              pickerMode === 'handover'
                                ? pickerPresence.value!.activeSessionId === s.sessionId
                                : extBindings[activePurpose] === s.sessionId;
                            const isBusy = bindingSessionId === s.sessionId;
                            return (
                              <button
                                type="button"
                                key={s.sessionId}
                                className="composer-chip"
                                disabled={isBusy}
                                onClick={async () => {
                                  if (pickerMode === 'handover') {
                                    await handleHandoverSelect(pickerPresence.value!, s.sessionId);
                                    return;
                                  }
                                  setBindingSessionId(s.sessionId);
                                  const ok = await onBindSession(
                                    pickerPresence.value!.agentId,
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
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
