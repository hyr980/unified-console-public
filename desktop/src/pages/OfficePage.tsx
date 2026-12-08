import { useEffect, useMemo, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import {
  ArrowUp,
  Bell,
  BrainCircuit,
  Camera,
  Check,
  CheckSquare,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  CornerUpLeft,
  ExternalLink,
  FileText,
  Filter,
  Folder,
  ImagePlus,
  Link2,
  Loader2,
  Mail,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  RefreshCw,
  RotateCcw,
  Search,
  Settings,
  Unlink,
  Users,
  X,
} from 'lucide-react';
import {
  fetchAgentWorkspaces,
  openExternalPath,
  readImageDataUrl,
  readOfficeMd,
  saveOfficeImage,
  saveOfficeMd,
} from '../api/client';
import type {
  AgentWorkspaceGroup,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
} from '../api/types';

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

function fileToDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result || ''));
    reader.onerror = () => reject(new Error('读取图片失败'));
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
        img.onerror = () => reject(new Error('图片解码失败'));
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
  // Strip @mentions and #seq tokens ONLY for counting effective words (keep them visible in the bubble!)
  const strippedForCount = trimmed
    .replace(/@[\w\u4e00-\u9fa5-]+/g, '')
    .replace(/#\d+/g, '');
  const totalEffective = Array.from(strippedForCount).filter((ch) => !isPunctOrSpace.test(ch)).length;

  if (totalEffective <= maxEffectiveChars) {
    return { shortText: trimmed, overflowMd: false, effectiveCount: totalEffective };
  }

  // For long reports (>60 effective chars): take the first clean sentence / paragraph naturally without cutting words in half
  const cleaned = trimmed.replace(/\*\*/g, '').replace(/`+/g, '');
  const firstPara = cleaned.split(/\r?\n/)[0].trim();

  // Prefer ending at the first natural sentence boundary (。！？) within 18..68 chars
  const sentenceMatch = firstPara.match(/^.{14,68}?[。！？]/);
  if (sentenceMatch) {
    return {
      shortText: sentenceMatch[0].trim(),
      overflowMd: true,
      effectiveCount: totalEffective,
    };
  }

  // Otherwise cut cleanly at maxEffectiveChars (excluding @mentions, #seq, punctuation, spaces)
  const chars = Array.from(firstPara);
  let effective = 0;
  let cutIdx = chars.length;
  const prefixTokenRanges: Array<[number, number]> = [];
  const tokenRe = /@[\w\u4e00-\u9fa5-]+|#\d+/g;
  let tm: RegExpExecArray | null;
  while ((tm = tokenRe.exec(firstPara)) !== null) {
    prefixTokenRanges.push([tm.index, tm.index + tm[0].length]);
  }
  const inExcludedToken = (pos: number) => prefixTokenRanges.some(([s, e]) => pos >= s && pos < e);

  let codeUnitPos = 0;
  for (let i = 0; i < chars.length; i++) {
    const ch = chars[i];
    if (!inExcludedToken(codeUnitPos) && !isPunctOrSpace.test(ch)) {
      effective++;
      if (effective >= maxEffectiveChars) {
        cutIdx = i + 1;
        break;
      }
    }
    codeUnitPos += ch.length;
  }

  const head = chars
    .slice(0, cutIdx)
    .join('')
    .replace(/[\s\p{P}\p{S}]+$/u, '');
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
        className="ghost-btn"
        style={{ fontSize: 11.5, padding: '6px 10px' }}
        onClick={() => void openExternalPath(img.path)}
        title={img.path}
      >
        <ImagePlus size={12} />
        <span>{img.name}</span>
      </button>
    );
  }

  return (
    <button
      onClick={() => onPreview(src, img.path, img.name)}
      title={`点击查看大图 · ${img.name}`}
      style={{
        padding: 0,
        borderRadius: 12,
        overflow: 'hidden',
        border: '1px solid rgba(255,255,255,0.14)',
        background: 'rgba(255,255,255,0.04)',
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
  members: OfficeMember[];
  messages: OfficeMessage[];
  tasks: OfficeTask[];
  alerts: OfficeAlert[];
  onSendMessage: (
    text: string,
    to: string[],
    task?: TaskAssignPayload,
    images?: OfficeImageAttachment[],
  ) => void;
  onLoadMore: () => void | Promise<void>;
  hasMoreMessages: boolean;
  onAckAlert: (subId: string) => void;
  onMemberAction: (memberId: OfficeMember['id'], action: 'wake' | 'status' | 'kick' | 'bind' | 'unbind') => void;
  onBindSession: (memberId: OfficeMember['id'], sessionId: string, workspace?: string) => Promise<boolean>;
  onUpdateMemberAvatar: (memberId: OfficeMember['id'] | 'boss', dataUrl: string | null) => void;
  onUpdateMemberNick: (memberId: OfficeMember['id'] | 'boss', nick: string) => void;
  onTaskAction: (taskId: string, action: 'reassign' | 'over') => void;
  onJumpMemberPermanent: (memberId: OfficeMember['id']) => void;
  onOpenDotWakeSettings: () => void;
  onNotify: (msg: string) => void;
}

type InspectorMode = 'members' | 'search' | 'tasks' | 'alerts';

export function OfficePage({
  entered,
  dotWakeEnabled,
  bossName,
  bossAvatarUrl,
  members,
  messages,
  tasks,
  alerts,
  onSendMessage,
  onLoadMore,
  hasMoreMessages,
  onAckAlert,
  onMemberAction,
  onBindSession,
  onUpdateMemberAvatar,
  onUpdateMemberNick,
  onTaskAction,
  onJumpMemberPermanent,
  onOpenDotWakeSettings,
  onNotify,
}: OfficePageProps) {
  const [inspectorOpen, setInspectorOpen] = useState(true);
  const [inspectorMode, setInspectorMode] = useState<InspectorMode>('members');
  const [bindPickerMember, setBindPickerMember] = useState<OfficeMember | null>(null);
  const [bindWorkspaces, setBindWorkspaces] = useState<AgentWorkspaceGroup[]>([]);
  const [bindSource, setBindSource] = useState<string>('');
  const [bindLoading, setBindLoading] = useState(false);
  const [bindError, setBindError] = useState<string>('');
  const [bindSearch, setBindSearch] = useState('');
  const [bindExpanded, setBindExpanded] = useState<Record<string, boolean>>({});
  const [bindingSessionId, setBindingSessionId] = useState<string | null>(null);

  const loadMemberWorkspaces = async (member: OfficeMember) => {
    setBindLoading(true);
    setBindError('');
    const res = await fetchAgentWorkspaces(member.id);
    setBindLoading(false);
    if (!res.ok) {
      setBindError(res.error || '无法读取宿主工作区列表');
      setBindWorkspaces([]);
      setBindSource('');
      return;
    }
    setBindWorkspaces(res.workspaces);
    setBindSource(res.source || '');
    const initExpanded: Record<string, boolean> = {};
    res.workspaces.forEach((ws, idx) => {
      const hasBound = Boolean(member.sessionId && ws.sessions.some((s) => s.sessionId === member.sessionId));
      if (idx === 0 || hasBound) initExpanded[ws.path] = true;
    });
    setBindExpanded(initExpanded);
  };

  const openBindPicker = (member: OfficeMember) => {
    setBindPickerMember(member);
    setBindSearch('');
    void loadMemberWorkspaces(member);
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
  const [selectedMemberId, setSelectedMemberId] = useState<OfficeMember['id'] | null>(
    members[0]?.id ?? null,
  );
  const lastMemberRef = useRef<OfficeMember | null>(null);

  const [draft, setDraft] = useState('');
  const [recipients, setRecipients] = useState<string[]>(['all']);
  const [recipientMenuOpen, setRecipientMenuOpen] = useState(false);
  const [taskMode, setTaskMode] = useState(false);
  const [taskTitle, setTaskTitle] = useState('');
  const [taskTimeout, setTaskTimeout] = useState(30);
  const [quoteMsg, setQuoteMsg] = useState<OfficeMessage | null>(null);
  const [pendingImages, setPendingImages] = useState<OfficeImageAttachment[]>([]);
  const [composerDragOver, setComposerDragOver] = useState(false);
  const [lightboxImage, setLightboxImage] = useState<{ src: string; path: string; name: string } | null>(null);
  const [mdReader, setMdReader] = useState<{ title: string; subtitle: string; content: string; filePath?: string } | null>(null);
  const [editingNick, setEditingNick] = useState(false);
  const [nickDraft, setNickDraft] = useState('');
  const [avatarHover, setAvatarHover] = useState(false);
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const avatarTargetRef = useRef<OfficeMember['id'] | 'boss'>(members[0]?.id ?? 'boss');
  const imageInputRef = useRef<HTMLInputElement | null>(null);
  const recipientWrapRef = useRef<HTMLDivElement | null>(null);

  const [searchQuery, setSearchQuery] = useState('');
  const [highlightSeq, setHighlightSeq] = useState<number | null>(null);
  const [filterMemberId, setFilterMemberId] = useState<OfficeMember['id'] | null>(null);
  const [nearTop, setNearTop] = useState(false);
  const [loadingMore, setLoadingMore] = useState(false);
  const [newlyLoadedCutoffSeq, setNewlyLoadedCutoffSeq] = useState<number | null>(null);
  const newlyLoadedTimerRef = useRef<number | null>(null);

  // Custom overlay scrollbar state (hidden until mouse enters scrollbar edge or dragging; keeps pointermove alive for dot-grid!)
  const [thumbHover, setThumbHover] = useState(false);
  const [thumbDragging, setThumbDragging] = useState(false);
  const [scrollMetrics, setScrollMetrics] = useState({ thumbTop: 0, thumbHeight: 0, scrollable: false });
  const dragScrollRef = useRef<{ startY: number; startScrollTop: number; maxScroll: number; trackTravel: number } | null>(null);

  const chatScrollRef = useRef<HTMLElement | null>(null);
  const listEndRef = useRef<HTMLDivElement | null>(null);
  const msgRefs = useRef<Record<number, HTMLDivElement | null>>({});

  function syncScrollMetrics() {
    const el = chatScrollRef.current;
    if (!el) return;
    const { scrollTop, scrollHeight, clientHeight } = el;
    const scrollable = scrollHeight > clientHeight + 8;
    const thumbHeight = scrollable ? Math.max(36, (clientHeight / scrollHeight) * clientHeight) : 0;
    const maxScroll = Math.max(1, scrollHeight - clientHeight);
    const trackTravel = Math.max(1, clientHeight - thumbHeight);
    const thumbTop = scrollable ? (scrollTop / maxScroll) * trackTravel : 0;
    setScrollMetrics({ thumbTop, thumbHeight, scrollable });
    setNearTop(scrollTop < 36 && scrollable);
  }

  useEffect(() => {
    syncScrollMetrics();
    window.addEventListener('resize', syncScrollMetrics);
    return () => window.removeEventListener('resize', syncScrollMetrics);
  }, [messages.length, filterMemberId]);

  useEffect(() => {
    if (!thumbDragging) return;
    const onMove = (e: PointerEvent) => {
      const info = dragScrollRef.current;
      const el = chatScrollRef.current;
      if (!info || !el) return;
      const dy = e.clientY - info.startY;
      const ratio = dy / info.trackTravel;
      el.scrollTop = Math.max(0, Math.min(info.maxScroll, info.startScrollTop + ratio * info.maxScroll));
      syncScrollMetrics();
    };
    const onUp = () => {
      setThumbDragging(false);
      dragScrollRef.current = null;
    };
    window.addEventListener('pointermove', onMove);
    window.addEventListener('pointerup', onUp);
    return () => {
      window.removeEventListener('pointermove', onMove);
      window.removeEventListener('pointerup', onUp);
    };
  }, [thumbDragging]);

  useEffect(() => {
    listEndRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [messages.length, taskMode]);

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

  const selectedMember = useMemo(
    () => members.find((m) => m.id === selectedMemberId) ?? null,
    [members, selectedMemberId],
  );
  if (selectedMember) lastMemberRef.current = selectedMember;
  const drawerMember = selectedMember ?? lastMemberRef.current;

  const visibleMessages = useMemo(() => {
    if (!filterMemberId) return messages;
    return messages.filter((m) => m.source === filterMemberId);
  }, [messages, filterMemberId]);

  const searchHits = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return messages.slice(-8).reverse();
    return messages
      .filter((m) => m.text.toLowerCase().includes(q) || m.sourceName.toLowerCase().includes(q))
      .reverse();
  }, [messages, searchQuery]);

  const recipientLabel = useMemo(() => {
    if (recipients.includes('all') || recipients.length === 0) return '@全体';
    return recipients
      .map((id) => `@${members.find((m) => m.id === id)?.name ?? id}`)
      .join(' ');
  }, [recipients, members]);

  function toggleRecipient(id: string) {
    if (id === 'all') {
      setRecipients(['all']);
      return;
    }
    setRecipients((prev) => {
      const cleaned = prev.filter((x) => x !== 'all');
      if (cleaned.includes(id)) {
        const next = cleaned.filter((x) => x !== id);
        return next.length === 0 ? ['all'] : next;
      }
      return [...cleaned, id];
    });
  }

  const activeTaskAssigneeId: OfficeMember['id'] = useMemo(() => {
    const first = recipients.find((r) => r !== 'all') as OfficeMember['id'] | undefined;
    return first ?? members[0]?.id ?? '';
  }, [recipients]);

  function toggleTaskMode() {
    setTaskMode((prev) => {
      const next = !prev;
      if (next && (recipients.includes('all') || recipients.length === 0)) {
        if (members[0]?.id) setRecipients([members[0].id]);
      }
      return next;
    });
  }

  useEffect(() => {
    setEditingNick(false);
  }, [selectedMemberId]);

  useEffect(() => {
    if (!lightboxImage && !mdReader) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setLightboxImage(null);
        setMdReader(null);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [lightboxImage, mdReader]);

  function openAvatarPicker(target: OfficeMember['id'] | 'boss') {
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
      onNotify('读取头像图片失败');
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
        onNotify(`保存图片 ${file.name} 失败`);
      }
    }
    if (savedList.length > 0) {
      setPendingImages((prev) => [...prev, ...savedList]);
    }
  }

  function handleComposerPaste(e: ClipboardEvent<HTMLTextAreaElement>) {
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
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length > 0) {
      void addImageFiles(files);
    }
  }

  function handleSend() {
    const text = draft.trim();
    const cleanTitle = taskTitle.trim();
    if (!text && !cleanTitle && pendingImages.length === 0) return;
    const finalText = quoteMsg ? `> ${quoteMsg.sourceName}: ${quoteMsg.text.slice(0, 48)}\n${text}` : text;
    const imgs = pendingImages.length > 0 ? [...pendingImages] : undefined;
    if (taskMode) {
      const resolvedTitle = cleanTitle || text.split('\n')[0].slice(0, 32) || '图片任务';
      onSendMessage(
        finalText || resolvedTitle,
        [activeTaskAssigneeId],
        {
          title: resolvedTitle,
          assigneeId: activeTaskAssigneeId,
          timeoutMinutes: taskTimeout,
          note: finalText,
        },
        imgs,
      );
      setTaskTitle('');
      setTaskMode(false);
    } else {
      onSendMessage(finalText, recipients, undefined, imgs);
    }
    setDraft('');
    setPendingImages([]);
    setQuoteMsg(null);
    setRecipientMenuOpen(false);
  }

  function jumpToMessage(seq: number) {
    const el = msgRefs.current[seq];
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightSeq(seq);
      window.setTimeout(() => setHighlightSeq((cur) => (cur === seq ? null : cur)), 1600);
    }
  }

  // Always dead-center in the viewport regardless of left/right island collapse state
  // 320px symmetric clearance on both sides clears the 288px right island + margins even at 1180px minWidth
  const fixedCenterWidth = 'clamp(480px, calc(100vw - 640px), 740px)';

  return (
    <div style={{ position: 'fixed', inset: 0, zIndex: 10, pointerEvents: 'none' }}>
      {/* Fixed Dead-Center Conversation Stage — flows smoothly behind composer with soft mask fade (never hard-clipped) */}
      <div
        style={{
          position: 'fixed',
          top: 48,
          bottom: 0,
          left: 0,
          right: 0,
          display: 'flex',
          justifyContent: 'center',
          pointerEvents: 'none',
        }}
      >
        <div style={{ position: 'relative', width: fixedCenterWidth, height: '100%', pointerEvents: 'auto' }}>
          <main
            ref={chatScrollRef}
            onScroll={syncScrollMetrics}
            className={entered ? 'chat-scroll-hidden edge-fade enter-pop' : 'chat-scroll-hidden edge-fade'}
            style={{
              width: '100%',
              height: '100%',
              paddingTop: 22,
              paddingRight: 18,
              paddingLeft: 10,
              paddingBottom: taskMode ? 236 : 138,
              display: 'flex',
              flexDirection: 'column',
              gap: 16,
              transition: 'padding-bottom 0.3s var(--spring)',
              WebkitMaskImage: taskMode
                ? 'linear-gradient(to bottom, transparent 0px, black 26px, black calc(100% - 238px), transparent calc(100% - 178px))'
                : 'linear-gradient(to bottom, transparent 0px, black 26px, black calc(100% - 140px), transparent calc(100% - 86px))',
              maskImage: taskMode
                ? 'linear-gradient(to bottom, transparent 0px, black 26px, black calc(100% - 238px), transparent calc(100% - 178px))'
                : 'linear-gradient(to bottom, transparent 0px, black 26px, black calc(100% - 140px), transparent calc(100% - 86px))',
            }}
          >
        <div style={{ marginTop: 'auto' }} />
        {hasMoreMessages && (
          <div
            style={{
              position: 'sticky',
              top: 4,
              zIndex: 15,
              display: 'flex',
              justifyContent: 'center',
              pointerEvents: 'none',
              height: nearTop || loadingMore ? 34 : 0,
              overflow: 'visible',
              transition: 'height 0.28s var(--spring)',
            }}
          >
            <button
              className="glass-island-strong load-more-pill"
              disabled={loadingMore}
              onClick={async () => {
                if (loadingMore) return;
                const prevFirstSeq = messages[0]?.seq ?? null;
                setLoadingMore(true);
                try {
                  await onLoadMore();
                  if (prevFirstSeq !== null) {
                    setNewlyLoadedCutoffSeq(prevFirstSeq);
                    if (newlyLoadedTimerRef.current) window.clearTimeout(newlyLoadedTimerRef.current);
                    newlyLoadedTimerRef.current = window.setTimeout(() => {
                      setNewlyLoadedCutoffSeq(null);
                    }, 900);
                  }
                } finally {
                  setLoadingMore(false);
                  setNearTop(false);
                }
              }}
              style={{
                pointerEvents: nearTop || loadingMore ? 'auto' : 'none',
                opacity: nearTop || loadingMore ? 1 : 0,
                transform: nearTop || loadingMore ? 'translateY(0) scale(1)' : 'translateY(-12px) scale(0.88)',
                padding: '6px 15px',
                borderRadius: 999,
                fontSize: 12,
                color: 'var(--text-primary)',
                display: 'inline-flex',
                alignItems: 'center',
                gap: 6,
                height: 30,
              }}
            >
              {loadingMore ? (
                <Loader2 size={12} className="uc-spin" />
              ) : (
                <ArrowUp size={12} className="load-more-arrow" />
              )}
              <span>{loadingMore ? '正在加载…' : '显示更多'}</span>
            </button>
          </div>
        )}
        {filterMemberId && (
          <div style={{ display: 'flex', justifyContent: 'center', marginBottom: 4 }}>
            <button
              className="glass-island"
              onClick={() => setFilterMemberId(null)}
              style={{ padding: '4px 12px', borderRadius: 999, fontSize: 12, color: 'var(--accent-blue)', display: 'inline-flex', alignItems: 'center', gap: 6 }}
            >
              <span>仅看 {members.find((m) => m.id === filterMemberId)?.name}</span>
              <X size={12} />
            </button>
          </div>
        )}
        {visibleMessages.map((m, idx) => {
          const highlighted = highlightSeq === m.seq;
          const isNewlyLoadedOlder = newlyLoadedCutoffSeq !== null && m.seq < newlyLoadedCutoffSeq;
          const olderStaggerMs = isNewlyLoadedOlder ? Math.min(idx, 12) * 28 : 0;
          const memberMatch = members.find((mem) => mem.id === m.source);
          const displayName = m.isBoss ? bossName : (memberMatch?.name ?? m.sourceName);
          const avatarUrl = m.isBoss ? bossAvatarUrl : memberMatch?.avatarUrl;
          const avatarChar = m.isBoss ? (displayName.slice(0, 1) || '老') : (memberMatch?.short ?? displayName.slice(0, 1));
          const targetLabels = (m.to ?? [])
            .filter((t) => t && t !== 'all' && t !== '@all')
            .map((id) => (id === 'boss' ? bossName : (members.find((mem) => mem.id === id)?.name ?? id)));
          return (
            <div
              key={m.id}
              className={isNewlyLoadedOlder ? 'bubble-row bubble-older-in' : 'bubble-row'}
              ref={(el) => {
                msgRefs.current[m.seq] = el;
              }}
              style={{
                display: 'flex',
                flexDirection: m.isBoss ? 'row-reverse' : 'row',
                alignItems: 'flex-start',
                gap: 10,
                ...(isNewlyLoadedOlder ? { animationDelay: `${olderStaggerMs}ms` } : {}),
              }}
            >
              {/* Member / Boss Avatar (click to change avatar) */}
              <button
                onClick={() => {
                  if (m.isBoss) openAvatarPicker('boss');
                  else if (memberMatch) openAvatarPicker(memberMatch.id);
                }}
                style={{
                  width: 30,
                  height: 30,
                  borderRadius: '50%',
                  flexShrink: 0,
                  marginTop: 18,
                  padding: 0,
                  overflow: 'hidden',
                  background: m.isBoss ? 'var(--surface-avatar-boss)' : 'var(--surface-avatar)',
                  border: m.isBoss ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                  backdropFilter: 'blur(12px)',
                  display: 'grid',
                  placeItems: 'center',
                  fontSize: 12,
                  fontWeight: 500,
                  color: 'var(--text-primary)',
                  boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.16)',
                  cursor: m.isBoss || memberMatch ? 'pointer' : 'default',
                }}
                title={`${displayName}（点击更换头像）`}
              >
                {avatarUrl ? (
                  <img
                    src={avatarUrl}
                    alt={displayName}
                    style={{ width: '100%', height: '100%', objectFit: 'cover', display: 'block' }}
                  />
                ) : (
                  avatarChar
                )}
              </button>

              <div
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  alignItems: m.isBoss ? 'flex-end' : 'flex-start',
                  gap: 5,
                  maxWidth: '78%',
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 8,
                    padding: '0 6px',
                    fontSize: 11.5,
                    color: 'var(--text-secondary)',
                  }}
                >
                  <span>{displayName}</span>
                  {targetLabels.length > 0 && (
                    <span
                      style={{
                        fontSize: 11,
                        padding: '1px 7px',
                        borderRadius: 999,
                        background: 'var(--surface-chip)',
                        border: '1px solid var(--border-glass)',
                        color: 'var(--accent-blue)',
                        fontWeight: 500,
                      }}
                    >
                      {targetLabels.map((name) => `@${name}`).join(' ')}
                    </span>
                  )}
                  <span className="mono bubble-hover-meta" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {m.time} · #{m.seq}
                  </span>
                </div>

                <div
                  className="bubble-card"
                  style={{
                    position: 'relative',
                    width: 'fit-content',
                    maxWidth: '100%',
                    padding: '9px 14px',
                    borderRadius: 16,
                    background: m.isBoss ? 'var(--bg-bubble-mine)' : 'var(--bg-bubble)',
                    border: highlighted
                      ? '1px solid var(--accent-blue)'
                      : m.isBoss
                        ? '1px solid var(--border-bubble-mine)'
                        : '1px solid var(--border-bubble)',
                    backdropFilter: 'blur(20px)',
                    boxShadow: highlighted
                      ? '0 0 24px rgba(159, 202, 255, 0.25)'
                      : 'var(--shadow-bubble)',
                    whiteSpace: 'pre-wrap',
                    lineHeight: 1.65,
                    transition: 'border-color 0.25s ease, box-shadow 0.25s ease',
                  }}
                >
                  {(() => {
                    const cleanForBubble = m.text.replace(/\n?\[附件MD:\s*[^\]]+\]/g, '').trim();
                    const { shortText, overflowMd, effectiveCount } = splitBubbleText(cleanForBubble, 60);
                    const attachedMd = extractAttachedMdPath(m.text);
                    const mdRefs = extractMdFileRefs(m.text);
                    return (
                      <>
                        {shortText && <div className="bubble-selectable">{shortText}</div>}
                        {m.images && m.images.length > 0 && (
                          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginTop: shortText ? 8 : 0 }}>
                            {m.images.map((img, i) => (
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
                                className="composer-chip"
                                onClick={async () => {
                                  let filePath = attachedMd?.path;
                                  let fullContent = cleanForBubble;
                                  if (filePath) {
                                    const diskContent = await readOfficeMd(filePath);
                                    if (diskContent) fullContent = diskContent;
                                  } else {
                                    const persisted = await saveOfficeMd(`msg-${m.seq}.md`, cleanForBubble);
                                    if (persisted) filePath = persisted.path;
                                  }
                                  setMdReader({
                                    title: attachedMd?.name || `msg-${m.seq}.md`,
                                    subtitle: `${displayName} · ${m.time} · #${m.seq} · ${effectiveCount} 字`,
                                    content: fullContent,
                                    filePath,
                                  });
                                }}
                                style={{
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 10,
                                  padding: '8px 11px',
                                  borderRadius: 12,
                                  background: 'rgba(255,255,255,0.055)',
                                  border: '1px solid rgba(255,255,255,0.12)',
                                  color: 'var(--text-primary)',
                                  textAlign: 'left',
                                  minWidth: 200,
                                }}
                              >
                                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                                  <span
                                    style={{
                                      width: 26,
                                      height: 26,
                                      borderRadius: 8,
                                      background: 'rgba(159,202,255,0.12)',
                                      border: '1px solid rgba(159,202,255,0.24)',
                                      display: 'grid',
                                      placeItems: 'center',
                                      color: 'var(--accent-blue)',
                                      flexShrink: 0,
                                    }}
                                  >
                                    <FileText size={13} />
                                  </span>
                                  <span style={{ display: 'flex', flexDirection: 'column', minWidth: 0 }}>
                                    <span style={{ fontSize: 12.5, fontWeight: 500, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                      {attachedMd?.name || `msg-${m.seq}.md`}
                                    </span>
                                    <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                                      正文附件 · {effectiveCount} 字
                                    </span>
                                  </span>
                                </span>
                                <span style={{ fontSize: 11, color: 'var(--accent-blue)', flexShrink: 0 }}>阅读</span>
                              </button>
                            )}
                            {mdRefs.map((ref) => (
                                <button
                                  key={ref.path}
                                  className="composer-chip"
                                  onClick={async () => {
                                    const diskContent = await readOfficeMd(ref.path);
                                    if (diskContent) {
                                      setMdReader({
                                        title: ref.name,
                                        subtitle: ref.path,
                                        content: diskContent,
                                        filePath: ref.path,
                                      });
                                    } else {
                                      void openExternalPath(ref.path);
                                    }
                                  }}
                                  style={{
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: 8,
                                    padding: '6px 10px',
                                    borderRadius: 11,
                                    background: 'rgba(255,255,255,0.04)',
                                    border: '1px solid var(--border-glass)',
                                    color: 'var(--text-secondary)',
                                    fontSize: 12,
                                  }}
                                >
                                  <FileText size={12} color="var(--accent-blue)" />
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
                      ...(m.isBoss ? { right: 'calc(100% + 8px)' } : { left: 'calc(100% + 8px)' }),
                      display: 'flex',
                      alignItems: 'center',
                      gap: 4,
                    }}
                  >
                    <button
                      className="icon-btn"
                      style={{ width: 22, height: 22 }}
                      title="引用回复"
                      onClick={() => setQuoteMsg(m)}
                    >
                      <CornerUpLeft size={12} />
                    </button>
                    <button
                      className="icon-btn"
                      style={{ width: 22, height: 22 }}
                      title="复制"
                      onClick={() => {
                        navigator.clipboard?.writeText(m.text);
                        onNotify('已复制消息');
                      }}
                    >
                      <Copy size={12} />
                    </button>
                  </div>
                </div>
              </div>
            </div>
          );
        })}
        <div ref={listEndRef} />
          </main>

          {/* Custom Hover-Only Overlay Scrollbar (dragging keeps window pointermove alive for dot-matrix spotlight) */}
          {scrollMetrics.scrollable && (
            <div
              onPointerEnter={() => setThumbHover(true)}
              onPointerLeave={() => setThumbHover(false)}
              style={{
                position: 'absolute',
                top: 18,
                bottom: taskMode ? 228 : 132,
                right: 0,
                width: 18,
                zIndex: 20,
                display: 'flex',
                justifyContent: 'center',
                transition: 'bottom 0.3s var(--spring)',
              }}
            >
              <div
                onPointerDown={(e) => {
                  e.preventDefault();
                  const el = chatScrollRef.current;
                  if (!el) return;
                  dragScrollRef.current = {
                    startY: e.clientY,
                    startScrollTop: el.scrollTop,
                    maxScroll: Math.max(1, el.scrollHeight - el.clientHeight),
                    trackTravel: Math.max(1, el.clientHeight - scrollMetrics.thumbHeight),
                  };
                  setThumbDragging(true);
                }}
                style={{
                  position: 'absolute',
                  top: scrollMetrics.thumbTop,
                  width: thumbDragging ? 7 : 6,
                  height: scrollMetrics.thumbHeight,
                  borderRadius: 999,
                  background: thumbDragging ? 'var(--thumb-bg-drag)' : 'var(--thumb-bg)',
                  border: '1px solid var(--border-glass)',
                  cursor: thumbDragging ? 'grabbing' : 'grab',
                  opacity: thumbHover || thumbDragging ? 1 : 0,
                  transition: thumbDragging ? 'none' : 'opacity 0.22s ease, background 0.15s ease, width 0.15s ease',
                }}
              />
            </div>
          )}
        </div>
      </div>

      {/* Bottom Floating Unified Composer Island — locked dead-center matching the chat stream */}
      <div
        style={{
          position: 'fixed',
          bottom: 22,
          left: 0,
          right: 0,
          display: 'flex',
          justifyContent: 'center',
          pointerEvents: 'none',
          zIndex: 25,
        }}
      >
        <div
          className={entered ? 'glass-island enter-bottom' : 'glass-island'}
          onDragOver={(e) => {
            e.preventDefault();
            if (!composerDragOver) setComposerDragOver(true);
          }}
          onDragLeave={() => setComposerDragOver(false)}
          onDrop={handleComposerDrop}
          style={{
            width: fixedCenterWidth,
            padding: '13px 16px 12px',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
            pointerEvents: 'auto',
            opacity: entered ? 1 : 0,
            borderColor: composerDragOver ? 'var(--accent-blue)' : undefined,
            boxShadow: composerDragOver ? '0 0 24px rgba(159,202,255,0.22)' : undefined,
            transition: 'border-color 0.2s ease, box-shadow 0.2s ease',
          }}
        >
        {pendingImages.length > 0 && (
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            {pendingImages.map((img, idx) => (
              <div
                key={`${img.path}-${idx}`}
                style={{
                  position: 'relative',
                  width: 58,
                  height: 58,
                  borderRadius: 11,
                  overflow: 'hidden',
                  border: '1px solid rgba(255,255,255,0.16)',
                  background: 'rgba(255,255,255,0.05)',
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
                  onClick={() => setPendingImages((prev) => prev.filter((_, i) => i !== idx))}
                  title="移除图片"
                  style={{
                    position: 'absolute',
                    top: 3,
                    right: 3,
                    width: 18,
                    height: 18,
                    borderRadius: '50%',
                    background: 'rgba(10,10,11,0.78)',
                    border: '1px solid rgba(255,255,255,0.2)',
                    color: '#fff',
                    display: 'grid',
                    placeItems: 'center',
                  }}
                >
                  <X size={10} />
                </button>
              </div>
            ))}
          </div>
        )}
        {quoteMsg && (
          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '5px 10px',
              borderRadius: 10,
              background: 'rgba(255,255,255,0.05)',
              fontSize: 12,
              color: 'var(--text-secondary)',
            }}
          >
            <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              回复 {quoteMsg.sourceName}：{quoteMsg.text}
            </span>
            <button className="icon-btn" style={{ width: 20, height: 20 }} onClick={() => setQuoteMsg(null)}>
              <X size={12} />
            </button>
          </div>
        )}

        {/* Smooth Spring-Expanding Task Assignment Drawer (Title + Assignee + Timeout) */}
        <div className="task-drawer-grid" data-open={taskMode}>
          <div className="task-drawer-inner">
            <div
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
                paddingBottom: 11,
                marginBottom: 4,
                borderBottom: '1px solid var(--hairline)',
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
                <span
                  style={{
                    fontSize: 11.5,
                    color: 'var(--accent-blue)',
                    background: 'var(--accent-blue-soft)',
                    padding: '2px 8px',
                    borderRadius: 999,
                    flexShrink: 0,
                  }}
                >
                  派发任务
                </span>
                <input
                  value={taskTitle}
                  onChange={(e) => setTaskTitle(e.target.value)}
                  placeholder="任务标题（留空则自动取下方首行）…"
                  style={{
                    flex: 1,
                    background: 'transparent',
                    border: 'none',
                    color: 'var(--text-primary)',
                    fontSize: 13,
                    fontWeight: 500,
                  }}
                />
              </div>

              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', flexWrap: 'wrap', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 5 }}>
                  <span style={{ fontSize: 11.5, color: 'var(--text-muted)', marginRight: 2 }}>执行者</span>
                  {members.map((m) => {
                    const picked = activeTaskAssigneeId === m.id;
                    return (
                      <button
                        key={m.id}
                        className="composer-chip"
                        onClick={() => setRecipients([m.id])}
                        style={{
                          padding: '3px 9px',
                          borderRadius: 999,
                          fontSize: 11.5,
                          background: picked ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                          border: picked ? '1px solid var(--border-chip-active)' : '1px solid var(--hairline)',
                          color: picked ? 'var(--text-primary)' : 'var(--text-secondary)',
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 5,
                        }}
                      >
                        <span className={`status-dot ${m.online ? 'online' : ''}`} style={{ width: 5, height: 5 }} />
                        <span>{m.name}</span>
                      </button>
                    );
                  })}
                </div>

                <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                  <Clock size={11} color="var(--text-muted)" />
                  {[10, 30, 60, 120].map((mins) => {
                    const active = taskTimeout === mins;
                    return (
                      <button
                        key={mins}
                        className="composer-chip mono"
                        onClick={() => setTaskTimeout(mins)}
                        style={{
                          padding: '2px 7px',
                          borderRadius: 999,
                          fontSize: 11,
                          background: active ? 'var(--accent-blue-soft)' : 'transparent',
                          border: active ? '1px solid rgba(159,202,255,0.34)' : '1px solid transparent',
                          color: active ? 'var(--accent-blue)' : 'var(--text-muted)',
                        }}
                      >
                        {mins}m
                      </button>
                    );
                  })}
                </div>
              </div>
            </div>
          </div>
        </div>

        <textarea
          rows={1}
          value={draft}
          onPaste={handleComposerPaste}
          onChange={(e) => {
            const val = e.target.value;
            setDraft(val);
            if (val.endsWith('@')) setRecipientMenuOpen(true);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter' && !e.shiftKey) {
              e.preventDefault();
              handleSend();
            }
          }}
          placeholder={taskMode ? '输入任务说明或验收要求…' : '发消息…（键入 @ 点名 · Ctrl+V 粘贴图片）'}
          style={{
            width: '100%',
            resize: 'none',
            background: 'transparent',
            border: 'none',
            color: 'var(--text-primary)',
            fontSize: 14,
            lineHeight: 1.55,
            maxHeight: 112,
          }}
        />

        <div ref={recipientWrapRef} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', position: 'relative' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <button
              className="composer-chip"
              onClick={() => setRecipientMenuOpen((v) => !v)}
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                padding: '5px 11px',
                borderRadius: 999,
                background: recipientMenuOpen ? 'var(--surface-chip-active)' : 'var(--surface-chip)',
                border: recipientMenuOpen ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                fontSize: 12,
                color: 'var(--text-primary)',
              }}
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

            <button
              className="composer-chip"
              onClick={toggleTaskMode}
              style={{
                padding: '5px 11px',
                borderRadius: 999,
                background: taskMode ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
                border: taskMode ? '1px solid var(--accent-blue)' : '1px solid var(--border-glass)',
                boxShadow: taskMode ? '0 0 14px rgba(159,202,255,0.18)' : 'none',
                fontSize: 12,
                color: taskMode ? 'var(--accent-blue)' : 'var(--text-secondary)',
              }}
            >
              任务
            </button>

            <button
              className="composer-chip"
              onClick={() => imageInputRef.current?.click()}
              title="选择图片发送（也支持 Ctrl+V 粘贴或拖入）"
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                padding: '5px 10px',
                borderRadius: 999,
                background: pendingImages.length > 0 ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                border: pendingImages.length > 0 ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                fontSize: 12,
                color: pendingImages.length > 0 ? 'var(--text-primary)' : 'var(--text-secondary)',
              }}
            >
              <ImagePlus size={13} />
              <span>{pendingImages.length > 0 ? `图片 ${pendingImages.length}` : '图片'}</span>
            </button>
          </div>

          <button
            className="composer-chip"
            onClick={handleSend}
            disabled={!draft.trim() && !taskTitle.trim() && pendingImages.length === 0}
            style={{
              width: 32,
              height: 32,
              borderRadius: '50%',
              background:
                draft.trim() || taskTitle.trim() || pendingImages.length > 0
                  ? taskMode
                    ? 'var(--accent-blue)'
                    : 'var(--btn-solid-bg)'
                  : 'var(--btn-disabled-bg)',
              color:
                draft.trim() || taskTitle.trim() || pendingImages.length > 0 ? 'var(--btn-solid-fg)' : 'var(--btn-disabled-fg)',
              display: 'grid',
              placeItems: 'center',
              boxShadow:
                taskMode && (draft.trim() || taskTitle.trim() || pendingImages.length > 0)
                  ? '0 0 18px rgba(159,202,255,0.4)'
                  : 'none',
            }}
            title={taskMode ? '派发任务 (Enter)' : '发送 (Enter)'}
          >
            <ArrowUp size={16} strokeWidth={2.4} />
          </button>

          {/* Upward Spring-Animated Recipient Selector Popover */}
          {recipientMenuOpen && (
            <div
              className="glass-island-strong popover-up"
              style={{
                position: 'absolute',
                left: 0,
                bottom: 'calc(100% + 12px)',
                width: 224,
                padding: 7,
                display: 'flex',
                flexDirection: 'column',
                gap: 2,
                zIndex: 40,
              }}
            >
              {[
                ...(!taskMode ? [{ id: 'all', name: '全体成员', short: '全', online: true }] : []),
                ...members.map((m) => ({ id: m.id, name: m.name, short: m.short, online: m.online })),
              ].map((opt) => {
                const checked = taskMode ? activeTaskAssigneeId === opt.id : recipients.includes(opt.id);
                return (
                  <button
                    key={opt.id}
                    className="composer-chip"
                    onClick={() => {
                      if (taskMode) {
                        setRecipients([opt.id]);
                        setRecipientMenuOpen(false);
                      } else {
                        toggleRecipient(opt.id);
                      }
                    }}
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      padding: '7px 9px',
                      borderRadius: 11,
                      background: checked ? 'var(--bg-active)' : 'transparent',
                      fontSize: 12.5,
                      color: checked ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                  >
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                      <span
                        style={{
                          width: 20,
                          height: 20,
                          borderRadius: '50%',
                          background: 'rgba(255,255,255,0.09)',
                          display: 'grid',
                          placeItems: 'center',
                          fontSize: 10.5,
                          color: 'var(--text-primary)',
                        }}
                      >
                        {opt.short}
                      </span>
                      <span>@{opt.name}</span>
                    </span>
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                      <span className={`status-dot ${opt.online ? 'online' : ''}`} />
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
        </div>
      </div>

      {/* Right Collapsible Compact Inspector Island */}
      {!inspectorOpen ? (
        <button
          className={entered ? 'glass-island edge-right enter-right' : 'glass-island edge-right'}
          onClick={() => setInspectorOpen(true)}
          style={{
            position: 'fixed',
            top: 48,
            right: 16,
            padding: '9px 13px',
            borderRadius: 999,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 8,
            pointerEvents: 'auto',
            zIndex: 30,
          }}
        >
          <PanelRightOpen size={15} />
          <span style={{ fontSize: 12.5 }}>成员</span>
          {alerts.length > 0 && <span className="status-dot error" />}
        </button>
      ) : (
        <aside
          className={entered ? 'glass-island edge-right enter-right' : 'glass-island edge-right'}
          style={{
            position: 'fixed',
            top: 48,
            right: 16,
            width: 288,
            maxHeight: 'calc(100vh - 64px)',
            overflowY: 'auto',
            padding: 14,
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
            pointerEvents: 'auto',
            zIndex: 30,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', padding: '0 2px' }}>
            <span style={{ fontWeight: 600, fontSize: 13 }}>
              {inspectorMode === 'members'
                ? '成员'
                : inspectorMode === 'search'
                  ? '查找记录'
                  : inspectorMode === 'tasks'
                    ? '任务'
                    : '告警'}
            </span>
            <div style={{ display: 'flex', alignItems: 'center', gap: 2 }}>
              <button
                className={`icon-btn ${inspectorMode === 'members' ? 'active' : ''}`}
                title="成员"
                onClick={() => setInspectorMode('members')}
              >
                <Users size={14} />
              </button>
              <button
                className={`icon-btn ${inspectorMode === 'search' ? 'active' : ''}`}
                title="查找聊天记录"
                onClick={() => setInspectorMode('search')}
              >
                <Search size={14} />
              </button>
              <button
                className={`icon-btn ${inspectorMode === 'tasks' ? 'active' : ''}`}
                title="任务"
                onClick={() => setInspectorMode('tasks')}
              >
                <CheckSquare size={14} />
              </button>
              <button
                className={`icon-btn ${inspectorMode === 'alerts' ? 'active' : ''}`}
                title="告警"
                onClick={() => setInspectorMode('alerts')}
                style={{ position: 'relative' }}
              >
                <Bell size={14} />
                {alerts.length > 0 && (
                  <span
                    className="status-dot error"
                    style={{ position: 'absolute', top: 4, right: 4, width: 5, height: 5 }}
                  />
                )}
              </button>
              <button className="icon-btn" title="收起浮岛" onClick={() => setInspectorOpen(false)}>
                <PanelRightClose size={14} />
              </button>
            </div>
          </div>

          {inspectorMode === 'members' && (
            <>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                {members.map((m) => {
                  const selected = selectedMemberId === m.id;
                  return (
                    <button
                      key={m.id}
                      className={`nav-item-btn ${selected ? 'active' : ''}`}
                      onClick={() => setSelectedMemberId(selected ? null : m.id)}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        padding: '8px 10px',
                        borderRadius: 12,
                      }}
                    >
                      <span style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
                        <span
                          style={{
                            width: 24,
                            height: 24,
                            borderRadius: '50%',
                            overflow: 'hidden',
                            background: 'rgba(255,255,255,0.09)',
                            border: '1px solid rgba(255,255,255,0.12)',
                            display: 'grid',
                            placeItems: 'center',
                            fontSize: 11,
                            color: 'var(--text-primary)',
                          }}
                        >
                          {m.avatarUrl ? (
                            <img src={m.avatarUrl} alt={m.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                          ) : (
                            m.short
                          )}
                        </span>
                        <span style={{ fontSize: 13 }}>{m.name}</span>
                      </span>
                      <span className={`status-dot ${m.online ? 'online' : ''}`} />
                    </button>
                  );
                })}
              </div>

              <div className="accordion-grid" data-open={Boolean(selectedMember)}>
                <div className="accordion-inner">
                  {drawerMember && ((selectedMember) => (
                    <div key={selectedMember.id} style={{ display: 'flex', flexDirection: 'column', gap: 10, paddingTop: 2 }}>
                      <div className="hairline" />
                    {/* Member Profile Row: Avatar Picker + Inline Nickname Edit */}
                    <div
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        padding: '6px 8px',
                        borderRadius: 12,
                        background: 'rgba(255,255,255,0.035)',
                        border: '1px solid var(--hairline)',
                      }}
                    >
                      <button
                        onClick={() => openAvatarPicker(selectedMember.id)}
                        onMouseEnter={() => setAvatarHover(true)}
                        onMouseLeave={() => setAvatarHover(false)}
                        title="点击从外部文件夹选择头像并保存至本地数据目录"
                        style={{
                          position: 'relative',
                          width: 36,
                          height: 36,
                          borderRadius: '50%',
                          overflow: 'hidden',
                          padding: 0,
                          flexShrink: 0,
                          background: 'rgba(255,255,255,0.1)',
                          border: '1px solid rgba(255,255,255,0.2)',
                          display: 'grid',
                          placeItems: 'center',
                          fontSize: 13,
                          fontWeight: 600,
                          color: 'var(--text-primary)',
                        }}
                      >
                        {selectedMember.avatarUrl ? (
                          <img
                            src={selectedMember.avatarUrl}
                            alt={selectedMember.name}
                            style={{ width: '100%', height: '100%', objectFit: 'cover' }}
                          />
                        ) : (
                          selectedMember.short
                        )}
                        <span
                          style={{
                            position: 'absolute',
                            inset: 0,
                            background: 'rgba(10,10,11,0.62)',
                            display: 'grid',
                            placeItems: 'center',
                            opacity: avatarHover ? 1 : 0,
                            transition: 'opacity 0.16s ease',
                          }}
                        >
                          <Camera size={13} color="#fff" />
                        </span>
                      </button>

                      <div style={{ flex: 1, minWidth: 0 }}>
                        {editingNick ? (
                          <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                            <input
                              autoFocus
                              value={nickDraft}
                              onChange={(e) => setNickDraft(e.target.value)}
                              onKeyDown={(e) => {
                                if (e.key === 'Enter') {
                                  const clean = nickDraft.trim();
                                  if (clean) onUpdateMemberNick(selectedMember.id, clean);
                                  setEditingNick(false);
                                } else if (e.key === 'Escape') {
                                  setEditingNick(false);
                                }
                              }}
                              style={{
                                width: '100%',
                                padding: '3px 7px',
                                borderRadius: 7,
                                background: 'rgba(255,255,255,0.08)',
                                border: '1px solid rgba(159,202,255,0.4)',
                                color: 'var(--text-primary)',
                                fontSize: 12.5,
                              }}
                            />
                            <button
                              className="icon-btn"
                              style={{ width: 22, height: 22 }}
                              title="保存昵称"
                              onClick={() => {
                                const clean = nickDraft.trim();
                                if (clean) onUpdateMemberNick(selectedMember.id, clean);
                                setEditingNick(false);
                              }}
                            >
                              <Check size={12} />
                            </button>
                          </div>
                        ) : (
                          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                            <span
                              style={{
                                fontSize: 13,
                                fontWeight: 500,
                                overflow: 'hidden',
                                textOverflow: 'ellipsis',
                                whiteSpace: 'nowrap',
                              }}
                            >
                              {selectedMember.name}
                            </span>
                            <button
                              className="icon-btn"
                              style={{ width: 20, height: 20 }}
                              title="修改昵称"
                              onClick={() => {
                                setNickDraft(selectedMember.name);
                                setEditingNick(true);
                              }}
                            >
                              <Pencil size={11} />
                            </button>
                          </div>
                        )}
                        <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                          {selectedMember.id}
                        </div>
                      </div>

                      {selectedMember.avatarUrl && (
                        <button
                          className="icon-btn"
                          style={{ width: 22, height: 22 }}
                          title="恢复默认头像"
                          onClick={() => onUpdateMemberAvatar(selectedMember.id, null)}
                        >
                          <RotateCcw size={11} />
                        </button>
                      )}
                    </div>
                    {typeof selectedMember.mood.intensity === 'number' ? (
                      <div
                        className="mono"
                        style={{
                          display: 'grid',
                          gridTemplateColumns: '1.2fr 1fr',
                          gap: 7,
                          fontSize: 11,
                        }}
                      >
                        {(() => {
                          const isEmpty = Boolean(selectedMember.mood.empty);
                          const amp = selectedMember.mood.intensity ?? 0;
                          const pct = isEmpty ? 0 : Math.max(0, Math.min(100, Math.round(amp * 100)));
                          const mins = selectedMember.mood.ageMinutes;
                          const ageText = isEmpty || typeof mins !== 'number' || !Number.isFinite(mins)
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
                              <div
                                style={{
                                  padding: '7px 8px',
                                  borderRadius: 10,
                                  background: 'rgba(255,255,255,0.035)',
                                  border: '1px solid var(--hairline)',
                                }}
                              >
                                <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                  {isEmpty ? '平静' : selectedMember.mood.label}
                                </div>
                                <div
                                  style={{
                                    marginTop: 5,
                                    height: 2,
                                    borderRadius: 2,
                                    background: 'rgba(255,255,255,0.08)',
                                    overflow: 'hidden',
                                  }}
                                >
                                  <div
                                    style={{
                                      width: `${pct}%`,
                                      height: '100%',
                                      background: 'var(--accent-blue)',
                                      transition: 'width 0.3s var(--spring)',
                                    }}
                                  />
                                </div>
                              </div>
                              <div
                                style={{
                                  padding: '7px 8px',
                                  borderRadius: 10,
                                  background: 'rgba(255,255,255,0.035)',
                                  border: '1px solid var(--hairline)',
                                }}
                              >
                                <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                  {isEmpty ? '余温 --' : `${ageText} · ${pct}%`}
                                </div>
                                <div
                                  style={{
                                    marginTop: 5,
                                    height: 2,
                                    borderRadius: 2,
                                    background: 'rgba(255,255,255,0.08)',
                                  }}
                                />
                              </div>
                            </>
                          );
                        })()}
                      </div>
                    ) : (
                      <div
                        className="mono"
                        style={{
                          display: 'grid',
                          gridTemplateColumns: 'repeat(3, 1fr)',
                          gap: 7,
                          fontSize: 11,
                        }}
                      >
                        {[
                          { k: 'V', v: selectedMember.mood.valence },
                          { k: 'A', v: selectedMember.mood.arousal },
                          { k: 'D', v: selectedMember.mood.dominance },
                        ].map((item) => {
                          const isEmpty = Boolean(selectedMember.mood.empty);
                          const signed = isEmpty
                            ? '--'
                            : item.v >= 0
                              ? `+${item.v.toFixed(2)}`
                              : item.v.toFixed(2);
                          const pct = isEmpty ? 0 : Math.max(0, Math.min(100, Math.round(((item.v + 1) / 2) * 100)));
                          return (
                            <div
                              key={item.k}
                              style={{
                                padding: '7px 8px',
                                borderRadius: 10,
                                background: 'rgba(255,255,255,0.035)',
                                border: '1px solid var(--hairline)',
                              }}
                            >
                              <div style={{ color: isEmpty ? 'var(--text-muted)' : 'var(--text-primary)' }}>
                                {item.k} {signed}
                              </div>
                              <div
                                style={{
                                  marginTop: 5,
                                  height: 2,
                                  borderRadius: 2,
                                  background: 'rgba(255,255,255,0.08)',
                                  overflow: 'hidden',
                                }}
                              >
                                <div
                                  style={{
                                    width: `${pct}%`,
                                    height: '100%',
                                    background: 'var(--accent-blue)',
                                    transition: 'width 0.3s var(--spring)',
                                  }}
                                />
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    )}

                    <div
                      className="mono"
                      style={{
                        fontSize: 11,
                        color: 'var(--text-secondary)',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                        whiteSpace: 'nowrap',
                      }}
                      title={
                        [selectedMember.mood.label, selectedMember.mood.moodLabel, selectedMember.mood.cause, selectedMember.workspace]
                          .filter(Boolean)
                          .join(' · ')
                      }
                    >
                      {[selectedMember.mood.label, selectedMember.mood.moodLabel, selectedMember.workspace]
                        .filter(Boolean)
                        .join(' · ')}
                    </div>
                    {selectedMember.mood.cause && !selectedMember.mood.empty && (
                      <div
                        style={{
                          fontSize: 11,
                          color: 'var(--text-muted)',
                          lineHeight: 1.45,
                          overflow: 'hidden',
                          textOverflow: 'ellipsis',
                          whiteSpace: 'nowrap',
                        }}
                        title={selectedMember.mood.cause}
                      >
                        {selectedMember.mood.cause}
                      </div>
                    )}

                    {selectedMember.id === 'dot' && (
                      <div
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          padding: '6px 9px',
                          borderRadius: 10,
                          background: 'rgba(255,255,255,0.035)',
                          border: '1px solid var(--hairline)',
                          fontSize: 12,
                        }}
                      >
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, color: 'var(--text-secondary)' }}>
                          <Mail size={12} />
                          <span>邮件唤醒 · {dotWakeEnabled ? '已开启' : '未启用'}</span>
                        </span>
                        <button
                          className="icon-btn"
                          style={{ width: 22, height: 22 }}
                          title="配置 Dot 邮件唤醒"
                          onClick={onOpenDotWakeSettings}
                        >
                          <Settings size={12} />
                        </button>
                      </div>
                    )}

                    <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 6 }}>
                      <button className="ghost-btn" onClick={() => onMemberAction(selectedMember.id, 'wake')}>
                        唤醒
                      </button>
                      <button className="ghost-btn" onClick={() => openBindPicker(selectedMember)}>
                        <Link2 size={11} />
                        绑定
                      </button>
                      <button className="ghost-btn danger" onClick={() => onMemberAction(selectedMember.id, 'kick')}>
                        断开
                      </button>
                    </div>

                    <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr 1fr', gap: 6 }}>
                      <button
                        className="ghost-btn"
                        style={{ padding: '5px 0', fontSize: 11.5 }}
                        onClick={() => setFilterMemberId((cur) => (cur === selectedMember.id ? null : selectedMember.id))}
                      >
                        <Filter size={11} />
                        {filterMemberId === selectedMember.id ? '看全部' : '只看TA'}
                      </button>
                      <button
                        className="ghost-btn"
                        style={{ padding: '5px 0', fontSize: 11.5 }}
                        onClick={() => onJumpMemberPermanent(selectedMember.id)}
                      >
                        <BrainCircuit size={11} />
                        永久层
                      </button>
                      <button
                        className="ghost-btn"
                        style={{ padding: '5px 0', fontSize: 11.5 }}
                        onClick={() => onMemberAction(selectedMember.id, 'unbind')}
                      >
                        <Unlink size={11} />
                        解绑
                      </button>
                    </div>
                  </div>
                  ))(drawerMember)}
                </div>
              </div>
            </>
          )}

          {inspectorMode === 'search' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <input
                value={searchQuery}
                onChange={(e) => setSearchQuery(e.target.value)}
                placeholder="搜索消息关键词…"
                style={{
                  width: '100%',
                  padding: '8px 11px',
                  borderRadius: 11,
                  background: 'rgba(255,255,255,0.05)',
                  border: '1px solid var(--border-glass)',
                  fontSize: 12.5,
                }}
              />
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                {searchHits.map((hit) => (
                  <button
                    key={hit.id}
                    onClick={() => jumpToMessage(hit.seq)}
                    style={{
                      textAlign: 'left',
                      padding: '8px 10px',
                      borderRadius: 11,
                      background: 'rgba(255,255,255,0.035)',
                      border: '1px solid var(--hairline)',
                    }}
                  >
                    <div style={{ fontSize: 11, color: 'var(--text-secondary)', marginBottom: 3 }}>
                      {hit.sourceName} · #{hit.seq}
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
                ))}
              </div>
            </div>
          )}

          {inspectorMode === 'tasks' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {tasks.map((t) => (
                <div
                  key={t.id}
                  style={{
                    padding: '9px 10px',
                    borderRadius: 12,
                    background: 'rgba(255,255,255,0.035)',
                    border: '1px solid var(--hairline)',
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 5,
                  }}
                >
                  <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
                    <span className="mono">{t.id}</span>
                    <span style={{ color: t.status === 'done' ? 'var(--accent-green)' : 'var(--accent-blue)' }}>
                      {t.status === 'done' ? '已完成' : t.status === 'running' ? '进行中' : t.status}
                    </span>
                  </div>
                  <div style={{ fontSize: 12.5 }}>{t.title}</div>
                  <div style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {t.assignee} · {t.updatedAt}
                  </div>
                  {t.status !== 'done' && (
                    <div style={{ display: 'flex', gap: 6, paddingTop: 2 }}>
                      <button
                        className="ghost-btn"
                        style={{ flex: 1, padding: '4px 0', fontSize: 11.5 }}
                        onClick={() => onTaskAction(t.id, 'reassign')}
                      >
                        改派
                      </button>
                      <button
                        className="ghost-btn"
                        style={{ flex: 1, padding: '4px 0', fontSize: 11.5 }}
                        onClick={() => onTaskAction(t.id, 'over')}
                      >
                        收口
                      </button>
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}

          {inspectorMode === 'alerts' && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {alerts.length === 0 ? (
                <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '10px 4px', textAlign: 'center' }}>
                  当前无待处理告警
                </div>
              ) : (
                alerts.map((a) => (
                  <div
                    key={a.subId}
                    style={{
                      padding: 10,
                      borderRadius: 12,
                      background: 'var(--accent-red-bg)',
                      border: '1px solid var(--accent-red-border)',
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 8,
                    }}
                  >
                    <div style={{ fontSize: 12, color: 'var(--accent-red)', fontWeight: 500 }}>
                      {a.agent} · {a.time}
                    </div>
                    <div style={{ fontSize: 12, lineHeight: 1.5 }}>{a.reason}</div>
                    <button className="ghost-btn" onClick={() => onAckAlert(a.subId)}>
                      我知道了
                    </button>
                  </div>
                ))
              )}
            </div>
          )}
        </aside>
      )}

      {/* Hidden File Pickers for Avatar & Chat Images */}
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

      {/* Frosted Glass Lightbox Preview Modal */}
      {lightboxImage && (
        <div
          onClick={() => setLightboxImage(null)}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 90,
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
            style={{
              maxWidth: '88vw',
              maxHeight: '86vh',
              padding: 14,
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <span className="mono" style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {lightboxImage.name}
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                <button
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={() => void openExternalPath(lightboxImage.path)}
                >
                  <ExternalLink size={12} />
                  外部打开
                </button>
                <button className="icon-btn" onClick={() => setLightboxImage(null)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <img
              src={lightboxImage.src}
              alt={lightboxImage.name}
              style={{
                maxWidth: '82vw',
                maxHeight: '74vh',
                borderRadius: 12,
                objectFit: 'contain',
              }}
            />
          </div>
        </div>
      )}

      {/* Markdown Attachment Reader Modal */}
      {mdReader && (
        <div
          onClick={() => setMdReader(null)}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 90,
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
            style={{
              width: 'min(720px, 90vw)',
              maxHeight: '82vh',
              padding: 20,
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <div style={{ minWidth: 0 }}>
                <div style={{ fontSize: 15, fontWeight: 600, display: 'flex', alignItems: 'center', gap: 8 }}>
                  <FileText size={15} color="var(--accent-blue)" />
                  <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                    {mdReader.title}
                  </span>
                </div>
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 3 }}>
                  {mdReader.subtitle}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                <button
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={() => {
                    navigator.clipboard?.writeText(mdReader.content);
                    onNotify('已复制 Markdown 全文');
                  }}
                >
                  <Copy size={12} />
                  复制全文
                </button>
                {mdReader.filePath && (
                  <button
                    className="ghost-btn"
                    style={{ fontSize: 11.5, padding: '4px 9px' }}
                    onClick={() => void openExternalPath(mdReader.filePath!)}
                  >
                    <ExternalLink size={12} />
                    打开文件
                  </button>
                )}
                <button className="icon-btn" onClick={() => setMdReader(null)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <div className="hairline" />
            <div
              className="bubble-selectable"
              style={{
                flex: 1,
                overflowY: 'auto',
                whiteSpace: 'pre-wrap',
                fontSize: 13.5,
                lineHeight: 1.75,
                color: 'var(--text-primary)',
                paddingRight: 6,
              }}
            >
              {mdReader.content}
            </div>
          </div>
        </div>
      )}

      {/* Workspace & Session Binding Picker Modal (UC Frosted Island) */}
      {bindPickerMember && (
        <div
          className="backdrop-in"
          onClick={() => setBindPickerMember(null)}
          onKeyDown={(e) => {
            if (e.key === 'Escape') setBindPickerMember(null);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 92,
            pointerEvents: 'auto',
            background: 'var(--backdrop-scrim-soft)',
            backdropFilter: 'blur(10px)',
            WebkitBackdropFilter: 'blur(10px)',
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
              width: 'min(540px, 88vw)',
              maxHeight: '76vh',
              borderRadius: 22,
              padding: '16px 18px 18px',
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
              border: '1px solid var(--border-glass)',
              boxShadow: 'var(--modal-shadow)',
            }}
          >
            {/* Header */}
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
                <span
                  style={{
                    width: 28,
                    height: 28,
                    borderRadius: '50%',
                    overflow: 'hidden',
                    background: 'var(--surface-avatar)',
                    border: '1px solid var(--border-glass)',
                    display: 'grid',
                    placeItems: 'center',
                    fontSize: 12,
                    fontWeight: 600,
                    color: 'var(--text-primary)',
                    flexShrink: 0,
                  }}
                >
                  {bindPickerMember.avatarUrl ? (
                    <img
                      src={bindPickerMember.avatarUrl}
                      alt={bindPickerMember.name}
                      style={{ width: '100%', height: '100%', objectFit: 'cover' }}
                    />
                  ) : (
                    bindPickerMember.short
                  )}
                </span>
                <div style={{ minWidth: 0 }}>
                  <div style={{ fontWeight: 600, fontSize: 13.5, color: 'var(--text-primary)', display: 'flex', alignItems: 'center', gap: 7 }}>
                    <span>绑定 {bindPickerMember.name} 的会话</span>
                    {bindSource && (
                      <span
                        style={{
                          fontSize: 10,
                          fontWeight: 500,
                          padding: '1px 7px',
                          borderRadius: 999,
                          background: 'rgba(255,255,255,0.06)',
                          color: 'var(--text-secondary)',
                        }}
                      >
                        {bindSource === 'plugin-live'
                          ? '实时'
                          : bindSource === 'plugin-cache'
                            ? '缓存'
                            : '已登记'}
                      </span>
                    )}
                  </div>
                  <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)', marginTop: 1 }}>
                    {bindPickerMember.sessionId
                      ? `当前：${bindPickerMember.sessionId.slice(0, 18)}`
                      : '当前未绑定办公会话'}
                  </div>
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <button
                  className="icon-btn"
                  title="刷新列表"
                  onClick={() => void loadMemberWorkspaces(bindPickerMember)}
                >
                  <RefreshCw size={13} className={bindLoading ? 'spin-icon' : undefined} />
                </button>
                <button className="icon-btn" title="关闭 (Esc)" onClick={() => setBindPickerMember(null)}>
                  <X size={14} />
                </button>
              </div>
            </div>

            <div className="hairline" />

            {/* Pill Search */}
            <div style={{ position: 'relative' }}>
              <Search
                size={13}
                style={{
                  position: 'absolute',
                  left: 13,
                  top: '50%',
                  transform: 'translateY(-50%)',
                  color: 'var(--text-muted)',
                  pointerEvents: 'none',
                }}
              />
              <input
                value={bindSearch}
                onChange={(e) => setBindSearch(e.target.value)}
                placeholder="搜索工作区或会话标题..."
                style={{
                  width: '100%',
                  padding: '7px 14px 7px 34px',
                  borderRadius: 999,
                  border: '1px solid var(--hairline)',
                  background: 'rgba(255,255,255,0.035)',
                  color: 'var(--text-primary)',
                  fontSize: 12.5,
                  outline: 'none',
                }}
              />
            </div>

            {/* Clean Workspace & Session List */}
            <div style={{ flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 6, paddingRight: 2 }}>
              {bindLoading && bindWorkspaces.length === 0 && (
                <div style={{ padding: '36px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5, display: 'flex', alignItems: 'center', justifyContent: 'center', gap: 8 }}>
                  <Loader2 size={13} className="spin-icon" />
                  <span>正在拉取宿主工作区...</span>
                </div>
              )}

              {!bindLoading && bindError && (
                <div style={{ padding: '28px 16px', textAlign: 'center', display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 6 }}>
                  <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>暂未获取到工作区列表</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {bindError}
                  </span>
                </div>
              )}

              {!bindLoading && !bindError && filteredBindWorkspaces.length === 0 && (
                <div style={{ padding: '36px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5 }}>
                  暂无可选工作区或会话
                </div>
              )}

              {filteredBindWorkspaces.map((ws) => {
                const isOpen = bindSearch.trim().length > 0 || Boolean(bindExpanded[ws.path]);
                return (
                  <div key={ws.path} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                    <button
                      className="composer-chip"
                      onClick={() => setBindExpanded((prev) => ({ ...prev, [ws.path]: !isOpen }))}
                      title={ws.path}
                      style={{
                        width: '100%',
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '7px 10px',
                        borderRadius: 12,
                        color: 'var(--text-primary)',
                        textAlign: 'left',
                      }}
                    >
                      <span style={{ display: 'flex', alignItems: 'center', gap: 7, minWidth: 0 }}>
                        {isOpen ? (
                          <ChevronDown size={13} color="var(--text-muted)" />
                        ) : (
                          <ChevronRight size={13} color="var(--text-muted)" />
                        )}
                        <Folder size={13} color="var(--accent-blue)" />
                        <span style={{ fontSize: 12.5, fontWeight: 600, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                          {ws.name}
                        </span>
                      </span>
                      <span style={{ display: 'flex', alignItems: 'center', gap: 8, flexShrink: 0 }}>
                        {ws.updatedAt > 0 && (
                          <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                            {formatSessionTime(ws.updatedAt)}
                          </span>
                        )}
                        <span
                          className="mono"
                          style={{
                            fontSize: 10,
                            padding: '1px 6px',
                            borderRadius: 999,
                            background: 'rgba(255,255,255,0.06)',
                            color: 'var(--text-secondary)',
                          }}
                        >
                          {ws.sessions.length}
                        </span>
                      </span>
                    </button>

                    <div className="accordion-grid" data-open={isOpen}>
                      <div className="accordion-inner">
                        <div style={{ paddingLeft: 18, paddingBottom: 4, display: 'flex', flexDirection: 'column', gap: 2 }}>
                          {ws.sessions.map((s) => {
                            const isBound = bindPickerMember.sessionId === s.sessionId;
                            const isBusy = bindingSessionId === s.sessionId;
                            return (
                              <button
                                key={s.sessionId}
                                className="composer-chip"
                                disabled={isBusy}
                                title={`${s.title}\n${s.sessionId}`}
                                onClick={async () => {
                                  setBindingSessionId(s.sessionId);
                                  const ok = await onBindSession(bindPickerMember.id, s.sessionId, ws.path);
                                  setBindingSessionId(null);
                                  if (ok) setBindPickerMember(null);
                                }}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 10,
                                  padding: '7px 10px',
                                  borderRadius: 11,
                                  background: isBound ? 'rgba(52,211,153,0.08)' : undefined,
                                  color: 'var(--text-primary)',
                                  textAlign: 'left',
                                }}
                              >
                                <span style={{ display: 'flex', alignItems: 'center', gap: 7, minWidth: 0, flex: 1 }}>
                                  {isBound && <span className="status-dot online" style={{ flexShrink: 0 }} />}
                                  <span style={{ fontSize: 12.5, whiteSpace: 'nowrap', overflow: 'hidden', textOverflow: 'ellipsis' }}>
                                    {s.title || s.sessionId}
                                  </span>
                                </span>
                                <span style={{ display: 'flex', alignItems: 'center', gap: 8, flexShrink: 0 }}>
                                  <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                                    {formatSessionTime(s.updatedAt || s.createdAt)}
                                  </span>
                                  {isBusy ? (
                                    <Loader2 size={12} className="spin-icon" color="var(--accent-blue)" />
                                  ) : isBound ? (
                                    <span style={{ fontSize: 10.5, color: 'var(--accent-green)', fontWeight: 500 }}>当前</span>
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
