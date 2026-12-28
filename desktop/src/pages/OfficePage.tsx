import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import { usePresence } from '../hooks/usePresence';
import {
  ArrowDown,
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
  fetchBindingsState,
  openExternalPath,
  readImageDataUrl,
  readOfficeMd,
  saveOfficeImage,
  saveOfficeMd,
  setWakeSync,
  type WakePurpose,
} from '../api/client';
import type {
  AgentWorkspaceGroup,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
} from '../api/types';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { ContextRing } from '../components/ContextRing';
import type { ContextRingSample } from '../components/contextRingState';
import {
  classifyMemberById,
  type MemberClassificationEvidence,
} from '../utils/memberClassification';
import { copyText } from '../utils/clipboard';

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

type InspectorMode = 'members' | 'search' | 'tasks' | 'alerts';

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
  const [bossAvatarBroken, setBossAvatarBroken] = useState(false);

  useEffect(() => {
    setBossAvatarBroken(false);
  }, [bossAvatarUrl]);

  const effectiveBossAvatarUrl = bossAvatarBroken ? bossAvatarFallbackUrl : bossAvatarUrl;
  const [bindPickerMember, setBindPickerMember] = useState<OfficeMember | null>(null);
  const [bindWorkspaces, setBindWorkspaces] = useState<AgentWorkspaceGroup[]>([]);
  const [bindSource, setBindSource] = useState<string>('');
  const [bindLoading, setBindLoading] = useState(false);
  const [bindError, setBindError] = useState<string>('');
  const [bindSearch, setBindSearch] = useState('');
  const [bindExpanded, setBindExpanded] = useState<Record<string, boolean>>({});
  const [bindingSessionId, setBindingSessionId] = useState<string | null>(null);
  const [bindSyncEnabled, setBindSyncEnabled] = useState(true);
  const [bindSyncBusy, setBindSyncBusy] = useState(false);
  const [bindPurpose, setBindPurpose] = useState<WakePurpose>('office');
  const [bindByPurpose, setBindByPurpose] = useState<Record<WakePurpose, string>>({
    office: '',
    garden: '',
    media: '',
  });
  // ⚠️ 2026-12-09：绑定弹窗的请求序号（见 loadMemberWorkspaces 的竞态说明）
  const bindReqIdRef = useRef(0);

  const loadMemberBindings = async (agentId: string) => {
    const res = await fetchBindingsState();
    if (!res.ok) return;
    const enabled = res.syncPurposes[agentId] !== false;
    setBindSyncEnabled(enabled);
    const next: Record<WakePurpose, string> = { office: '', garden: '', media: '' };
    for (const b of res.bindings) {
      if (b.agentId === agentId && (b.purpose === 'office' || b.purpose === 'garden' || b.purpose === 'media')) {
        next[b.purpose] = b.sessionId || '';
      }
    }
    setBindByPurpose(next);
  };

  // ⚠️ 2026-12-09 修：关闭绑定弹窗要清理状态 + 作废在途请求。
  // 原先直接 setBindPickerMember(null)：bindError/bindSearch/bindWorkspaces/bindingSessionId
  // 全部残留 ⇒ 下次打开别的成员会先闪一下上一个人的旧数据；
  // 而在途请求返回后仍会 setState 到已关闭的弹窗上。
  const closeBindPicker = () => {
    bindReqIdRef.current++;
    setBindPickerMember(null);
    setBindWorkspaces([]);
    setBindSource('');
    setBindError('');
    setBindSearch('');
    setBindExpanded({});
    setBindingSessionId(null);
    setBindLoading(false);
  };

  const loadMemberWorkspaces = async (member: OfficeMember) => {
    // ⚠️ 2026-12-09 修：加请求序号 + try/finally。
    // ① 原先无 try/catch：fetchAgentWorkspaces 抛错时 setBindLoading(false) 永不执行
    //    ⇒ 弹窗永久转圈，用户只能关掉重开。
    // ② 原先无请求序号：在 A 成员还没返回时切到 B，A 的陈旧响应会覆盖 B 的列表
    //    ⇒ 界面上是 B 的成员名、下面列的却是 A 的工作区，绑错会话。
    const reqId = ++bindReqIdRef.current;
    setBindLoading(true);
    setBindError('');
    try {
      const res = await fetchAgentWorkspaces(member.id);
      // 过期响应直接丢弃：只有最后一次请求的结果才落地
      if (reqId !== bindReqIdRef.current) return;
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
    } catch (e) {
      if (reqId !== bindReqIdRef.current) return;
      setBindError(e instanceof Error ? `读取工作区失败：${e.message}` : '读取工作区失败');
      setBindWorkspaces([]);
      setBindSource('');
    } finally {
      // 只给最新那次请求复位 loading，否则过期请求会把新请求的转圈提前关掉
      if (reqId === bindReqIdRef.current) setBindLoading(false);
    }
  };

  const openBindPicker = (member: OfficeMember) => {
    setBindPickerMember(member);
    setBindSearch('');
    setBindPurpose('office');
    setBindByPurpose({ office: member.sessionId || '', garden: '', media: '' });
    void loadMemberWorkspaces(member);
    void loadMemberBindings(member.id);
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
  // ⚠️ 2026-12-09 新增：改派/收口的确认态。
  // 这两个都是不可撤销的（改派会把任务转走、收口会结束任务），原先单击即执行。
  const [reassignTask, setReassignTask] = useState<OfficeTask | null>(null);
  const [overTask, setOverTask] = useState<OfficeTask | null>(null);
  const reassignPresence = usePresence(reassignTask, 170);
  const overPresence = usePresence(overTask, 170);
  const [taskActing, setTaskActing] = useState(false);
  const [nickDraft, setNickDraft] = useState('');
  const [avatarHover, setAvatarHover] = useState(false);
  const avatarInputRef = useRef<HTMLInputElement | null>(null);
  const avatarTargetRef = useRef<OfficeMember['id'] | 'boss'>(members[0]?.id ?? 'boss');
  const imageInputRef = useRef<HTMLInputElement | null>(null);
  // ⚠️ 2026-12-09：输入框 ref，引用回复后把焦点送回来（原先引用后焦点留在按钮上）
  const composerRef = useRef<HTMLTextAreaElement | null>(null);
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
    // ⚠️ 2026-12-09：滚动到底就把未读清零（用户已经看到了）
    const atBottom = scrollHeight - scrollTop - clientHeight < 40;
    atBottomRef.current = atBottom;
    if (atBottom) setUnreadCount(0);
  }

  useEffect(() => {
    syncScrollMetrics();
    window.addEventListener('resize', syncScrollMetrics);
    // ⚠️ 2026-12-09 修：内容高度变化不只有 messages.length。
    // 图片加载完成、任务抽屉展开/收起都会改 scrollHeight，原先只依赖 length
    // ⇒ 自定义滚动条滑块比例停在旧值，thumb 会比实际短或长。
    const el = chatScrollRef.current;
    const ro =
      el && typeof ResizeObserver !== 'undefined' ? new ResizeObserver(() => syncScrollMetrics()) : null;
    if (el && ro) ro.observe(el);
    return () => {
      window.removeEventListener('resize', syncScrollMetrics);
      ro?.disconnect();
    };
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

  // ⚠️ 2026-12-09 修：自动滚底只在「用户本来就在底部」时跟随。
  // 原先无条件 scrollIntoView ⇒ 上翻读历史时任何一条新消息（或自己点「任务」切换模式）
  // 都会把视图拽回底部，没有未读提示也没有跳回入口，等于不让人读历史。
  // 判据：距底 < 40px 才算「在底部」。
  //
  // ⚠️ 二次修正（2026-12-09）：自己刚发的消息必须落底，不能算未读。
  // 否则用户上翻看历史时发一条消息，界面还停在上面、连自己发的那条都看不到。
  // 做法：记录本地下一次追加的条数，自己发的消息不计入未读且强制滚底。
  const atBottomRef = useRef(true);
  const [unreadCount, setUnreadCount] = useState(0);
  const lastMsgCountRef = useRef(messages.length);
  const pendingOwnSendsRef = useRef(0);

  // ⚠️ 2026-12-09 修：组件挂载（切走页面再切回来）时要主动落底。
  // 老大反馈：切别的页面再切回办公室，聊天流跑到最上面，每次都要自己划。
  // 根因：切页时 OfficePage 卸载再挂载，滚动容器是全新的、初始 scrollTop=0；
  // 而下面的自动滚底 effect 只在 messages.length 变化时跑 —— 条数没变就不滚，
  // 于是停在顶部。挂载时 messages 已经有内容，所以这里要显式落一次底。
  const didInitialScrollRef = useRef(false);
  useEffect(() => {
    if (didInitialScrollRef.current) return;
    // ⚠️ 只有真的有消息才落底并标记完成；消息还没到（首次 hydrate 还在跑）
    // 就先不标记，等数据到位后的下一轮 effect 再落。
    if (messages.length === 0) return;
    didInitialScrollRef.current = true;
    // 等一帧让消息节点都提交到 DOM 再滚，否则 scrollHeight 还是 0
    window.requestAnimationFrame(() => {
      const cur = chatScrollRef.current;
      if (!cur) return;
      cur.scrollTop = cur.scrollHeight;
      atBottomRef.current = true;
      syncScrollMetrics();
    });
  }, [messages.length]);

  // 未读胶囊离底距离：实测输入框上沿（见胶囊处说明）
  const composerWrapRef = useRef<HTMLDivElement | null>(null);
  const [unreadBottom, setUnreadBottom] = useState(136);
  useEffect(() => {
    if (unreadCount <= 0) return;
    const measure = () => {
      const el = composerWrapRef.current;
      if (!el) return;
      const top = el.getBoundingClientRect().top;
      // 胶囊贴在输入框上沿上方 10px；夹在合理范围内防异常值
      const bottom = window.innerHeight - top + 10;
      setUnreadBottom(Math.max(60, Math.min(window.innerHeight - 120, bottom)));
    };
    measure();
    window.addEventListener('resize', measure);
    return () => window.removeEventListener('resize', measure);
  }, [unreadCount, pendingImages.length, taskMode, draft]);

  useEffect(() => {
    const grew = messages.length - lastMsgCountRef.current;
    lastMsgCountRef.current = messages.length;
    if (grew <= 0) {
      // 条数没变（只是切了任务模式等）：不滚不动，避免误扰
      return;
    }
    // 消耗掉「自己刚发的」配额：这些不算未读，强制落底
    const own = Math.min(grew, pendingOwnSendsRef.current);
    if (own > 0) pendingOwnSendsRef.current -= own;
    if (own > 0 || atBottomRef.current) {
      atBottomRef.current = true;
      listEndRef.current?.scrollIntoView({ behavior: 'smooth' });
      setUnreadCount(0);
      return;
    }
    // 用户在读历史且是别人发的新消息：只累计计数，不动滚动位置
    setUnreadCount((n) => n + (grew - own));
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

  // ⚠️ 2026-12-09 新增：统一的 Esc 处理，按层级只关最上面那个浮层。
  // 原先三个弹窗各管各的：绑定弹窗的 Esc 挂在不可聚焦的 div onKeyDown 上
  // （keydown 冒不到它，**Esc 根本关不掉**），另两个靠 window 监听但互相不认层级，
  // 两个弹窗同时开时按 Esc 关的是先注册的那个，屏幕上还留着一个。
  // 层级从高到低：改派/收口确认 > 绑定弹窗 > mdReader > lightbox > 收件人菜单。
  const lightboxPresence = usePresence(lightboxImage, 175);
  const mdReaderPresence = usePresence(mdReader, 175);
  const bindPickerPresence = usePresence(bindPickerMember, 175);

  const anyModalOpen = Boolean(
    reassignTask || overTask || bindPickerMember || mdReader || lightboxImage,
  );
  useEffect(() => {
    if (!anyModalOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      if (reassignTask) setReassignTask(null);
      else if (overTask) setOverTask(null);
      else if (bindPickerMember) closeBindPicker();
      else if (mdReader) setMdReader(null);
      else if (lightboxImage) setLightboxImage(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [anyModalOpen, reassignTask, overTask, bindPickerMember, mdReader, lightboxImage]);

  // ⚠️ 2026-12-09 修：弹窗焦点管理。
  // 原先打开弹窗后焦点仍留在背后的触发按钮上，Tab 会从背后继续走（能绕到背后的
  // 永久层面板去点别的「恢复」）；关闭后焦点落到 body，键盘用户每次要重新 Tab 整页。
  // 现在：打开时记住触发元素 → 焦点移进弹窗第一个可聚焦元素；关闭后归还给触发元素。
  const modalTriggerRef = useRef<HTMLElement | null>(null);
  const modalLayerRef = useRef<HTMLDivElement | null>(null);
  const hadModalRef = useRef(false);
  useEffect(() => {
    if (anyModalOpen && !hadModalRef.current) {
      // 刚打开：记下当前焦点（触发元素）
      modalTriggerRef.current = document.activeElement as HTMLElement | null;
      const el = modalLayerRef.current;
      const dialogs = el?.querySelectorAll<HTMLElement>('[role="dialog"]');
      const activeDialog = dialogs && dialogs.length > 0 ? dialogs[dialogs.length - 1] : null;
      const first = activeDialog?.querySelector<HTMLElement>(
        'button:not(:disabled), input:not(:disabled), textarea:not(:disabled), [tabindex]:not([tabindex="-1"])',
      );
      first?.focus();
    } else if (!anyModalOpen && hadModalRef.current) {
      // 刚全部关闭：把焦点还给触发元素（等一帧，等 DOM 提交）
      const trigger = modalTriggerRef.current;
      window.requestAnimationFrame(() => {
        if (trigger && trigger.isConnected) trigger.focus();
      });
      modalTriggerRef.current = null;
    }
    hadModalRef.current = anyModalOpen;
  }, [anyModalOpen]);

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

  // 成员列表可能在任务框打开之后才加载；默认接收人始终由当前列表计算。
  const activeTaskAssigneeId: OfficeMember['id'] =
    recipients.find((id) => id !== 'all') ?? members[0]?.id ?? '';
  const taskHasNoAssignee = taskMode && !activeTaskAssigneeId;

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

  // ⚠️ 2026-12-09 修：发送改成异步 + 防连点 + 失败回填。
  // 原先同步清空 draft/pendingImages/quoteMsg 再调 onSendMessage（返回 void），
  // 发送失败时用户打的那段字和挂的图直接消失，找不回来；
  // 且没有 in-flight 标记，快速双击 Enter 会把同一条消息发两遍。
  const sendingRef = useRef(false);
  const [sending, setSending] = useState(false);
  const [sendPulse, setSendPulse] = useState(false);
  const sendPulseTimerRef = useRef<number | null>(null);
  const draftRef = useRef(draft);
  draftRef.current = draft;

  // 输入框随字数/行数自适应撑高，不挤掉上方文字；超过最大高度后再开启内部滚动
  const COMPOSER_MIN_HEIGHT = 24;
  const COMPOSER_MAX_HEIGHT = 220;
  useLayoutEffect(() => {
    const el = composerRef.current;
    if (!el) return;
    el.style.height = 'auto';
    const next = Math.min(Math.max(el.scrollHeight, COMPOSER_MIN_HEIGHT), COMPOSER_MAX_HEIGHT);
    el.style.height = `${next}px`;
    el.style.overflowY = el.scrollHeight > COMPOSER_MAX_HEIGHT ? 'auto' : 'hidden';
  }, [draft, taskMode]);

  useEffect(() => {
    return () => {
      if (sendPulseTimerRef.current != null) window.clearTimeout(sendPulseTimerRef.current);
    };
  }, []);

  function scrollChatToBottom(behavior: ScrollBehavior = 'smooth') {
    const el = chatScrollRef.current;
    if (!el) return;
    el.scrollTo({ top: el.scrollHeight, behavior });
    atBottomRef.current = true;
    setUnreadCount(0);
  }

  async function handleSend() {
    if (sendingRef.current || taskHasNoAssignee) return;
    const text = draft.trim();
    const cleanTitle = taskTitle.trim();
    if (!text && !cleanTitle && pendingImages.length === 0) return;
    const finalText = quoteMsg ? `> ${quoteMsg.sourceName}: ${quoteMsg.text.slice(0, 48)}\n${text}` : text;
    const imgs = pendingImages.length > 0 ? [...pendingImages] : undefined;
    // 先留一份快照，仅在真实发送失败且用户未继续输入新内容时原样回填
    const snapshot = { draft, taskTitle, quoteMsg, pendingImages, taskMode };

    // 乐观立即清空输入 + 重置高度 + 触发发出动效 + 立刻沉底消息流（消除发送延迟与留字）
    pendingOwnSendsRef.current = Math.min(3, pendingOwnSendsRef.current + 1);
    setDraft('');
    setTaskTitle('');
    setTaskMode(false);
    setPendingImages([]);
    setQuoteMsg(null);
    setRecipientMenuOpen(false);
    setSendPulse(true);
    if (sendPulseTimerRef.current != null) window.clearTimeout(sendPulseTimerRef.current);
    sendPulseTimerRef.current = window.setTimeout(() => setSendPulse(false), 360);

    scrollChatToBottom('smooth');
    window.requestAnimationFrame(() => scrollChatToBottom('smooth'));

    sendingRef.current = true;
    setSending(true);
    try {
      let result: 'sent' | 'local' | 'failed' | void;
      if (snapshot.taskMode) {
        const resolvedTitle = cleanTitle || text.split('\n')[0].slice(0, 32) || '图片任务';
        result = await onSendMessage(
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
      } else {
        result = await onSendMessage(finalText, recipients, undefined, imgs);
      }
      if (result === 'failed') {
        pendingOwnSendsRef.current = Math.max(0, pendingOwnSendsRef.current - 1);
        // 失败：若用户还没接着打新字，把原内容完整还回去，不丢字
        if (!draftRef.current.trim()) {
          setDraft(snapshot.draft);
          setTaskTitle(snapshot.taskTitle);
          setQuoteMsg(snapshot.quoteMsg);
          setPendingImages(snapshot.pendingImages);
          setTaskMode(snapshot.taskMode);
        }
        return;
      }
      // 后端确认后再次确保消息流在底部
      window.requestAnimationFrame(() => scrollChatToBottom('smooth'));
    } finally {
      sendingRef.current = false;
      setSending(false);
    }
  }

  function jumpToMessage(seq: number) {
    const el = msgRefs.current[seq];
    if (el) {
      el.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightSeq(seq);
      window.setTimeout(() => setHighlightSeq((cur) => (cur === seq ? null : cur)), 1600);
    }
  }

  // Always dead-center in the viewport regardless of left/right island collapse state.
  // 532px = 左导航岛展开占位 228（left 16 + 宽 212）+ 右侧浮岛占位 304（right 16 + 宽 288）。
  // 用两栏都展开时的实际占位来算，可用宽度 ≥ 760 就固定 760（定稿值），
  // 窗口再窄才收缩避免与两侧重叠 —— 最小窗口 1180 时中间剩 648。
  // 只依赖 100vw、不读两栏收放状态，所以「收放时气泡宽度不变」。
  const fixedCenterWidth = 'clamp(480px, calc(100vw - 532px), 760px)';

  return (
    <div
      ref={modalLayerRef}
      style={{ position: 'fixed', inset: 0, zIndex: 'var(--z-page)', pointerEvents: 'none' }}
    >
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
            // ⚠️ 2026-12-09 修：入场动画要等消息真的到了才播。
            // 原先只看 entered —— 那是启动动画的进度信号，翻 true 时 hydrate 可能还没跑完，
            // 消息列表还是空的：动画播完才把内容整块塞进来，看起来就是「硬切」。
            // 现在要求 entered 且已有消息才加 enter-pop；消息晚到时会平滑淡入而不是砸进来。
            className={
              entered && messages.length > 0
                ? 'chat-scroll-hidden edge-fade enter-pop'
                : 'chat-scroll-hidden edge-fade'
            }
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
              // 消息还没到时先别占位（opacity 0），到了再跟 enter-pop 一起淡入
              opacity: entered && messages.length === 0 ? 0 : undefined,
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
              zIndex: 'var(--z-page-sticky)',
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
                // ⚠️ 2026-12-09 修：prepend 旧消息后要补偿 scrollTop。
                // 原先把旧消息插到顶部却不改 scrollTop ⇒ 视口跳到新内容顶部，
                // 正在读的那条被顶出屏幕，「显示更多」形同跳页。
                // 做法：记下加载前的 scrollHeight，加载后把差值加回 scrollTop，
                // 这样用户眼里的那条消息原地不动。
                const el = chatScrollRef.current;
                const prevScrollHeight = el?.scrollHeight ?? 0;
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
                  // ⚠️ 2026-12-09 二次修正：补偿要分两次做，不能只在 rAF 量一次。
                  // 旧消息带 0.38s 入场动画（bubble-older-in，从 translateY(-16px) scale(0.96)
                  // 落到位，还有最多 12×28ms 的 stagger）—— rAF 那帧元素还在位移途中，
                  // 量出的 scrollHeight 偏小，补偿量算错，「显示更多」后位置还是会漂。
                  // 现在：① rAF 先按当前量到的值补一次（立刻生效，避免闪一下）
                  //      ② 420ms 后（动画全落位）再量一次，只补**新增的**差值。
                  // ⚠️ 用 compensated 记账：两次都按「总差值」补会翻倍，
                  //    所以第二次只补 (总差值 - 已补量)。
                  let compensated = 0;
                  const applyCompensation = () => {
                    const cur = chatScrollRef.current;
                    if (!cur) return;
                    const total = cur.scrollHeight - prevScrollHeight;
                    const need = total - compensated;
                    if (need > 0) {
                      cur.scrollTop += need;
                      compensated = total;
                      syncScrollMetrics();
                    }
                  };
                  window.requestAnimationFrame(applyCompensation);
                  window.setTimeout(applyCompensation, 420);
                } finally {
                  setLoadingMore(false);
                  syncScrollMetrics();
                }
              }}
              style={{
                pointerEvents: nearTop || loadingMore ? 'auto' : 'none',
                opacity: nearTop || loadingMore ? 1 : 0,
                transform: nearTop || loadingMore ? 'translateY(0) scale(1)' : 'translateY(-12px) scale(0.88)',
                padding: '6px 15px',
                borderRadius: 'var(--radius-pill)',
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
              style={{ padding: '4px 12px', borderRadius: 'var(--radius-pill)', fontSize: 12, color: 'var(--accent-blue)', display: 'inline-flex', alignItems: 'center', gap: 6 }}
            >
              <span>仅看 {members.find((m) => m.id === filterMemberId)?.name}</span>
              <X size={12} />
            </button>
          </div>
        )}
        {/* ⚠️ 2026-12-09 新增：未读胶囊。用户上翻读历史时新消息不再强拉回底部，
            改为在这里累计计数，点一下才跳到底。aria-live 让读屏也能感知有新消息。

            ⚠️ 二次修正：不能用 position:sticky —— 它在滚动容器里仍占文档流高度，
            胶囊一出现就把下面的消息整体往下推，消失时又弹回去，内容会跟着抖。
            改成 fixed 浮在输入框上方，不占高度、不影响排版。

            ⚠️ 三次修正：不能写死 bottom 数值。输入框本身 bottom:22，且高度会变
            （textarea 最高 112 + 待发图片区），写死会让胶囊有时压在输入框上、有时离得老远。
            改为每次渲染后实测输入框的真实上沿，胶囊贴在它上面 10px。 */}
        {unreadCount > 0 && (
          <div
            style={{
              position: 'fixed',
              bottom: unreadBottom,
              left: 0,
              right: 0,
              zIndex: 'var(--z-page-float)',
              display: 'flex',
              justifyContent: 'center',
              pointerEvents: 'none',
            }}
          >
            <button
              type="button"
              className="glass-island-strong enter-pop"
              aria-live="polite"
              onClick={() => {
                atBottomRef.current = true;
                setUnreadCount(0);
                listEndRef.current?.scrollIntoView({ behavior: 'smooth' });
              }}
              style={{
                pointerEvents: 'auto',
                padding: '6px 15px',
                borderRadius: 'var(--radius-pill)',
                fontSize: 12,
                color: 'var(--text-primary)',
                display: 'inline-flex',
                alignItems: 'center',
                gap: 6,
                minHeight: 30,
                cursor: 'pointer',
              }}
            >
              <ArrowDown size={12} />
              <span>{unreadCount} 条新消息</span>
            </button>
          </div>
        )}
        {visibleMessages.map((m, idx) => {
          const highlighted = highlightSeq === m.seq;
          const isNewlyLoadedOlder = newlyLoadedCutoffSeq !== null && m.seq < newlyLoadedCutoffSeq;
          const olderStaggerMs = isNewlyLoadedOlder ? Math.min(idx, 12) * 28 : 0;
          const memberMatch = members.find((mem) => mem.id === m.source);
          const displayName = m.isBoss ? bossName : (memberMatch?.name ?? m.sourceName);
          const avatarUrl = m.isBoss ? effectiveBossAvatarUrl : memberMatch?.avatarUrl;
          const avatarChar = m.isBoss ? (displayName.slice(0, 1) || '老') : (memberMatch?.short ?? displayName.slice(0, 1));
          const canChangeAvatar = m.isBoss ? !bossAvatarFromGitHub : Boolean(memberMatch);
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
              {/* Member / Boss Avatar (click to change avatar when not synced from GitHub) */}
              <button
                onClick={() => {
                  if (m.isBoss) {
                    if (!bossAvatarFromGitHub) openAvatarPicker('boss');
                  } else if (memberMatch) {
                    openAvatarPicker(memberMatch.id);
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
                  // ⚠️ 2026-12-09：头像淡入需要绝对定位的底层字符头像，容器得是定位上下文
                  position: 'relative',
                  background: m.isBoss ? 'var(--surface-avatar-boss)' : 'var(--surface-avatar)',
                  border: m.isBoss ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                  backdropFilter: 'blur(12px)',
                  display: 'grid',
                  placeItems: 'center',
                  fontSize: 12,
                  fontWeight: 500,
                  color: 'var(--text-primary)',
                  boxShadow: 'inset 0 1px 0 rgba(255,255,255,0.16)',
                  cursor: canChangeAvatar ? 'pointer' : 'default',
                }}
                title={
                  m.isBoss && bossAvatarFromGitHub
                    ? `${displayName} · GitHub 头像`
                    : canChangeAvatar
                      ? `${displayName}（点击更换头像）`
                      : displayName
                }
              >
                {/* 默认字符头像打底，<img> 叠在上层；不再用内联 opacity:0 + onLoad 改 DOM，
                    避免 React 重渲染把已缓存图片的 opacity 覆盖回 0 导致头像变空白。 */}
                <span
                  aria-hidden={Boolean(avatarUrl)}
                  style={{
                    position: avatarUrl ? 'absolute' : 'static',
                    inset: 0,
                    display: avatarUrl ? 'grid' : 'block',
                    placeItems: 'center',
                    zIndex: 0,
                  }}
                >
                  {avatarChar}
                </span>
                {avatarUrl ? (
                  <img
                    src={avatarUrl}
                    alt={displayName}
                    onError={() => {
                      if (m.isBoss && bossAvatarFromGitHub && !bossAvatarBroken) {
                        setBossAvatarBroken(true);
                      }
                    }}
                    style={{
                      position: 'relative',
                      zIndex: 1,
                      width: '100%',
                      height: '100%',
                      objectFit: 'cover',
                      display: 'block',
                    }}
                  />
                ) : null}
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
                    flexWrap: 'wrap',
                    alignItems: 'center',
                    gap: '4px 8px',
                    padding: '0 6px',
                    fontSize: 11.5,
                    color: 'var(--text-secondary)',
                    minWidth: 0,
                  }}
                >
                  <span style={{ flexShrink: 0 }}>{displayName}</span>
                  {targetLabels.length > 0 && (
                    <span
                      style={{
                        display: 'inline-flex',
                        flexWrap: 'wrap',
                        alignItems: 'center',
                        gap: 4,
                        minWidth: 0,
                        maxWidth: '100%',
                      }}
                    >
                      {targetLabels.map((name, ti) => (
                        <span
                          key={`${name}-${ti}`}
                          style={{
                            fontSize: 11,
                            padding: '1px 7px',
                            borderRadius: 'var(--radius-pill)',
                            background: 'var(--surface-chip)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--accent-blue)',
                            fontWeight: 500,
                            maxWidth: 160,
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                            whiteSpace: 'nowrap',
                          }}
                          title={`@${name}`}
                        >
                          @{name}
                        </span>
                      ))}
                    </span>
                  )}
                  <span className="mono bubble-hover-meta" style={{ fontSize: 11, color: 'var(--text-muted)', flexShrink: 0 }}>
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
                    borderRadius: 'var(--radius-card)',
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
                    overflowWrap: 'anywhere',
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
                                  let loadFailed = false;
                                  if (filePath) {
                                    const diskContent = await readOfficeMd(filePath);
                                    if (diskContent) fullContent = diskContent;
                                    else loadFailed = true;
                                  } else {
                                    const persisted = await saveOfficeMd(`msg-${m.seq}.md`, cleanForBubble);
                                    if (persisted) filePath = persisted.path;
                                  }
                                  setMdReader({
                                    title: attachedMd?.name || `msg-${m.seq}.md`,
                                    subtitle: loadFailed
                                      ? `${displayName} · ${m.time} · #${m.seq} · 附件读取失败，已回退消息正文`
                                      : `${displayName} · ${m.time} · #${m.seq} · ${effectiveCount} 字`,
                                    content: loadFailed
                                      ? `> ⚠️ 未能读取本地附件（${filePath}），已回退显示消息气泡内容：\n\n${fullContent}`
                                      : fullContent,
                                    filePath,
                                  });
                                }}
                                style={{
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 10,
                                  padding: '8px 11px',
                                  borderRadius: 'var(--radius-control)',
                                  background: 'var(--surface-chip)',
                                  border: '1px solid var(--border-glass)',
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
                                      setMdReader({
                                        title: ref.name,
                                        subtitle: `${ref.path} · 本地读取失败`,
                                        content: `> ⚠️ 无法读取文件 \`${ref.path}\`（文件可能已移动、删除或无权限），可尝试外部打开确认。`,
                                        filePath: ref.path,
                                      });
                                    }
                                  }}
                                  style={{
                                    display: 'flex',
                                    alignItems: 'center',
                                    gap: 8,
                                    padding: '6px 10px',
                                    borderRadius: 'var(--radius-control)',
                                    background: 'var(--surface-subtle)',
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
                      type="button"
                      className="icon-btn"
                      style={{ width: 28, height: 28 }}
                      aria-label="引用回复这条消息"
                      title="引用回复"
                      onClick={() => {
                        setQuoteMsg(m);
                        if (!m.isBoss && m.source && m.source !== 'boss' && m.source !== 'system' && m.source !== 'user') {
                          setRecipients([m.source]);
                        }
                        // ⚠️ 2026-12-09：引用后把焦点送回输入框，
                        // 原先点了没反馈且焦点留在按钮上，用户得自己再点一次输入框才能打字。
                        window.requestAnimationFrame(() => composerRef.current?.focus());
                      }}
                    >
                      <CornerUpLeft size={12} aria-hidden />
                    </button>
                    <button
                      type="button"
                      className="icon-btn"
                      style={{ width: 28, height: 28 }}
                      aria-label="复制这条消息"
                      title="复制"
                      onClick={async () => {
                        // ⚠️ 2026-12-09 修：await + catch。
                        // 原先 `navigator.clipboard?.writeText()` 的 Promise 既没 await 也没 catch，
                        // Tauri webview 下 reject 时仍然无条件弹「已复制消息」—— 骗用户。
                        // 现在走统一入口 copyText（现代 API 失败会降级到 execCommand）。
                        try {
                          await copyText(m.text);
                          onNotify('已复制消息');
                        } catch (err) {
                          onNotify(`复制失败：${err instanceof Error ? err.message : '剪贴板不可用'}`);
                        }
                      }}
                    >
                      <Copy size={12} aria-hidden />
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
                zIndex: 'var(--z-page-float)',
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
                  borderRadius: 'var(--radius-pill)',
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
        ref={composerWrapRef}
        style={{
          position: 'fixed',
          bottom: 22,
          left: 0,
          right: 0,
          display: 'flex',
          justifyContent: 'center',
          pointerEvents: 'none',
          zIndex: 'var(--z-page-overlay)',
        }}
      >
        <div
          className={`${entered ? 'glass-island enter-bottom' : 'glass-island'} office-composer-island${sendPulse ? ' is-send-pulse' : ''}`}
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
          }}
        >
        {pendingImages.length > 0 && (
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
            {pendingImages.map((img, idx) => (
              <div
                key={`${img.path}-${idx}`}
                className="office-image-thumb"
                style={{
                  position: 'relative',
                  width: 58,
                  height: 58,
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
                    border: '1px solid var(--border-strong)',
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
            className="enter-swap"
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 8,
              padding: '5px 10px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              fontSize: 12,
              color: 'var(--text-secondary)',
            }}
          >
            <span style={{ minWidth: 0, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              回复 {quoteMsg.sourceName}：{quoteMsg.text}
            </span>
            <button type="button" className="icon-btn" aria-label="取消引用" style={{ width: 20, height: 20, flexShrink: 0 }} onClick={() => setQuoteMsg(null)}>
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
                    borderRadius: 'var(--radius-pill)',
                    flexShrink: 0,
                  }}
                >
                  派发任务
                </span>
                <input
                  className="office-composer-input"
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
                          borderRadius: 'var(--radius-pill)',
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
                          borderRadius: 'var(--radius-pill)',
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
          ref={composerRef}
          className="office-composer-textarea"
          rows={1}
          value={draft}
          aria-label={taskMode ? '任务说明' : '消息内容'}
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
          placeholder={taskMode ? '输入任务说明或验收要求…' : '发消息…（键入 @ 点名 · Ctrl+V 粘贴图片）'}
          style={{
            width: '100%',
            resize: 'none',
            background: 'transparent',
            border: 'none',
            color: 'var(--text-primary)',
            fontSize: 14,
            lineHeight: 1.55,
            minHeight: 24,
            maxHeight: 220,
            overflowY: 'hidden',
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
                borderRadius: 'var(--radius-pill)',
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
                borderRadius: 'var(--radius-pill)',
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
                borderRadius: 'var(--radius-pill)',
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
            type="button"
            className={`composer-chip office-send-btn${sendPulse ? ' is-launching' : ''}`}
            onClick={() => void handleSend()}
            disabled={sending || taskHasNoAssignee || (!draft.trim() && !taskTitle.trim() && pendingImages.length === 0)}
            aria-label={taskMode ? '派发任务' : '发送消息'}
            aria-busy={sending}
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
              cursor: sending ? 'progress' : undefined,
              boxShadow:
                taskMode && (draft.trim() || taskTitle.trim() || pendingImages.length > 0)
                  ? '0 0 18px rgba(159,202,255,0.4)'
                  : 'none',
            }}
            title={sending ? '发送中…' : taskHasNoAssignee ? '还没有可选的任务接收人' : taskMode ? '派发任务 (Enter)' : '发送 (Enter)'}
          >
            {sending ? <Loader2 size={16} strokeWidth={2.4} className="uc-spin" /> : <ArrowUp size={16} strokeWidth={2.4} />}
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
                zIndex: 'var(--z-dropdown)',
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
                      borderRadius: 'var(--radius-control)',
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
                          background: 'var(--surface-avatar)',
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
            borderRadius: 'var(--radius-pill)',
            display: 'inline-flex',
            alignItems: 'center',
            gap: 8,
            pointerEvents: 'auto',
            zIndex: 'var(--z-island)',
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
            zIndex: 'var(--z-island)',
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
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <SidebarMemberList
                members={members}
                selectedId={selectedMemberId}
                onSelect={setSelectedMemberId}
                renderTrailing={(member) => {
                  const memberKind = classifyMemberById(member.id, memberEvidence);
                  const sample =
                    member.sessionId && contextSnapshots
                      ? contextSnapshots[member.sessionId] ?? null
                      : null;
                  return (
                    <span
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 8,
                        flexShrink: 0,
                      }}
                    >
                      <ContextRing
                        memberKind={memberKind}
                        sessionKey={member.sessionId}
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
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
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
                          background: 'var(--surface-avatar)',
                          border: '1px solid var(--border-strong)',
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
                                background: 'var(--surface-avatar)',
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
                                  borderRadius: 'var(--radius-sm)',
                                  background: 'var(--surface-subtle)',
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
                                    background: 'var(--surface-track)',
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
                                  borderRadius: 'var(--radius-sm)',
                                  background: 'var(--surface-subtle)',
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
                                    background: 'var(--surface-track)',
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
                                borderRadius: 'var(--radius-sm)',
                                background: 'var(--surface-subtle)',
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
                                  background: 'var(--surface-track)',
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
                          borderRadius: 'var(--radius-sm)',
                          background: 'var(--surface-subtle)',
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
                          title="远程成员邮件唤醒"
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
            </div>
          )}

          {inspectorMode === 'search' && (
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div style={{ position: 'relative', display: 'flex', alignItems: 'center' }}>
                <input
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  placeholder="搜索消息关键词…"
                  style={{
                    width: '100%',
                    padding: searchQuery ? '8px 30px 8px 11px' : '8px 11px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                    fontSize: 12.5,
                  }}
                />
                {searchQuery && (
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label="清空搜索"
                    onClick={() => setSearchQuery('')}
                    style={{ position: 'absolute', right: 4, width: 22, height: 22, padding: 0 }}
                  >
                    <X size={12} />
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
                      className="composer-chip"
                      onClick={() => jumpToMessage(hit.seq)}
                      style={{
                        textAlign: 'left',
                        padding: '8px 10px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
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
                  ))
                )}
              </div>
            </div>
          )}

          {inspectorMode === 'tasks' && (
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {tasks.length === 0 ? (
                <div className="fade-in" style={{ fontSize: 12, color: 'var(--text-muted)', padding: '14px 4px', textAlign: 'center' }}>
                  当前暂无任务
                </div>
              ) : (
                tasks.map((t) => (
                <div
                  key={t.id}
                  style={{
                    padding: '9px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-subtle)',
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
                      {/* ⚠️ 2026-12-09 修：改派/收口都不再单击即执行。
                          改派原先在后端盲转给「成员列表里的下一个人」，误点即误转；
                          收口是结束任务，也不可撤销。现在都先弹确认。 */}
                      <button
                        type="button"
                        className="ghost-btn"
                        style={{ flex: 1, padding: '4px 0', fontSize: 11.5, minHeight: 28 }}
                        aria-haspopup="dialog"
                        onClick={() => setReassignTask(t)}
                      >
                        改派
                      </button>
                      <button
                        type="button"
                        className="ghost-btn"
                        style={{ flex: 1, padding: '4px 0', fontSize: 11.5, minHeight: 28 }}
                        aria-haspopup="dialog"
                        onClick={() => setOverTask(t)}
                      >
                        收口
                      </button>
                    </div>
                  )}
                </div>
                ))
              )}
            </div>
          )}

          {inspectorMode === 'alerts' && (
            <div className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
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
                      borderRadius: 'var(--radius-control)',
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
      {lightboxPresence.present && lightboxPresence.value && (
        <div
          className="backdrop-in"
          data-closing={lightboxPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-label="图片预览"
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
            style={{
              maxWidth: '88vw',
              maxHeight: '86vh',
              padding: 14,
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12, minWidth: 0 }}>
              <span
                className="mono"
                style={{
                  fontSize: 12,
                  color: 'var(--text-secondary)',
                  minWidth: 0,
                  flex: 1,
                  overflow: 'hidden',
                  textOverflow: 'ellipsis',
                  whiteSpace: 'nowrap',
                }}
                title={lightboxPresence.value.name}
              >
                {lightboxPresence.value.name}
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px' }}
                  onClick={() => void openExternalPath(lightboxPresence.value!.path)}
                >
                  <ExternalLink size={12} />
                  外部打开
                </button>
                <button type="button" className="icon-btn" aria-label="关闭预览" onClick={() => setLightboxImage(null)}>
                  <X size={15} />
                </button>
              </div>
            </div>
            <img
              src={lightboxPresence.value.src}
              alt={lightboxPresence.value.name}
              style={{
                maxWidth: '82vw',
                maxHeight: '74vh',
                borderRadius: 'var(--radius-control)',
                objectFit: 'contain',
              }}
            />
          </div>
        </div>
      )}

      {/* Markdown Attachment Reader Modal */}
      {mdReaderPresence.present && mdReaderPresence.value && (
        <div
          className="backdrop-in"
          data-closing={mdReaderPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-label="Markdown 正文阅读"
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
                    {mdReaderPresence.value.title}
                  </span>
                </div>
                <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 3 }}>
                  {mdReaderPresence.value.subtitle}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  style={{ fontSize: 11.5, padding: '4px 9px', minHeight: 28 }}
                  onClick={async () => {
                    // ⚠️ 2026-12-09 修：await + catch（同气泡复制那个坑）
                    try {
                      await copyText(mdReaderPresence.value!.content);
                      onNotify('已复制 Markdown 全文');
                    } catch (err) {
                      onNotify(`复制失败：${err instanceof Error ? err.message : '剪贴板不可用'}`);
                    }
                  }}
                >
                  <Copy size={12} aria-hidden />
                  复制全文
                </button>
                {mdReaderPresence.value.filePath && (
                  <button
                    className="ghost-btn"
                    style={{ fontSize: 11.5, padding: '4px 9px' }}
                    onClick={() => void openExternalPath(mdReaderPresence.value!.filePath!)}
                  >
                    <ExternalLink size={12} />
                    打开文件
                  </button>
                )}
                <button type="button" className="icon-btn" aria-label="关闭阅读窗口" onClick={() => setMdReader(null)}>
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
              {mdReaderPresence.value.content}
            </div>
          </div>
        </div>
      )}

      {/* Workspace & Session Binding Picker Modal (UC Frosted Island) */}
      {bindPickerPresence.present && bindPickerPresence.value && (
        <div
          className="backdrop-in"
          data-closing={bindPickerPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-labelledby="uc-bind-title"
          onClick={(e) => {
            // ⚠️ 2026-12-09 修：只有点遮罩本身才关（点弹窗内容不能关）。
            // 原先整层 onClick 直接关 ⇒ 在弹窗里点搜索框、点列表都会把弹窗关掉。
            if (e.target === e.currentTarget) closeBindPicker();
          }}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal-nested)',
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
              borderRadius: 'var(--radius-island)',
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
                  {bindPickerPresence.value.avatarUrl ? (
                    <img
                      src={bindPickerPresence.value.avatarUrl}
                      alt={bindPickerPresence.value.name}
                      style={{ width: '100%', height: '100%', objectFit: 'cover' }}
                    />
                  ) : (
                    bindPickerPresence.value.short
                  )}
                </span>
                <div style={{ minWidth: 0 }}>
                  <div style={{ fontWeight: 600, fontSize: 13.5, color: 'var(--text-primary)', display: 'flex', alignItems: 'center', gap: 7 }}>
                    <span id="uc-bind-title">绑定 {bindPickerPresence.value.name} 的会话</span>
                    {bindSource && (
                      <span
                        style={{
                          fontSize: 10,
                          fontWeight: 500,
                          padding: '1px 7px',
                          borderRadius: 'var(--radius-pill)',
                          background: 'var(--surface-chip)',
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
                    {bindPickerPresence.value.sessionId
                      ? `当前：${bindPickerPresence.value.sessionId.slice(0, 18)}`
                      : '当前未绑定办公会话'}
                  </div>
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <button
                  className="icon-btn"
                  title="刷新列表"
                  onClick={() => void loadMemberWorkspaces(bindPickerPresence.value!)}
                >
                  <RefreshCw size={13} className={bindLoading ? 'spin-icon' : undefined} />
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="关闭绑定弹窗"
                  title="关闭 (Esc)"
                  onClick={closeBindPicker}
                >
                  <X size={14} aria-hidden />
                </button>
              </div>
            </div>

            <div className="hairline" />

            {/* 三端唤醒同步开关 + 独立分项选择 */}
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)', fontWeight: 500 }}>
                  同步绑定（办公室 · 花园 · 媒体）
                </span>
                <button
                  type="button"
                  role="switch"
                  aria-checked={bindSyncEnabled}
                  disabled={bindSyncBusy}
                  onClick={async () => {
                    const id = bindPickerPresence.value!.id;
                    const next = !bindSyncEnabled;
                    setBindSyncBusy(true);
                    const r = await setWakeSync(id, next);
                    setBindSyncBusy(false);
                    if (r.ok) setBindSyncEnabled(next);
                  }}
                  style={{
                    padding: '3px 10px',
                    borderRadius: 'var(--radius-pill)',
                    fontSize: 11.5,
                    fontWeight: 600,
                    border: '1px solid var(--hairline)',
                    background: bindSyncEnabled ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
                    color: bindSyncEnabled ? 'var(--accent-blue)' : 'var(--text-muted)',
                    cursor: bindSyncBusy ? 'default' : 'pointer',
                  }}
                >
                  {bindSyncEnabled ? '同步开' : '各自调'}
                </button>
              </div>
              {!bindSyncEnabled && (
                <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 6 }}>
                  {([
                    ['office', '办公室'],
                    ['garden', '花园'],
                    ['media', '媒体账号'],
                  ] as const).map(([key, label]) => {
                    const active = bindPurpose === key;
                    const bound = Boolean(bindByPurpose[key]);
                    return (
                      <button
                        key={key}
                        type="button"
                        aria-pressed={active}
                        onClick={() => setBindPurpose(key)}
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
                          gap: 6,
                          cursor: 'pointer',
                        }}
                      >
                        <span
                          className={`status-dot ${bound ? 'online' : ''}`}
                          style={{ width: 6, height: 6, opacity: bound ? 1 : 0.25 }}
                        />
                        {label}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>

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
                  padding: bindSearch ? '7px 32px 7px 34px' : '7px 14px 7px 34px',
                  borderRadius: 'var(--radius-pill)',
                  border: '1px solid var(--hairline)',
                  background: 'var(--surface-subtle)',
                  color: 'var(--text-primary)',
                  fontSize: 12.5,
                }}
              />
              {bindSearch && (
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="清空搜索"
                  onClick={() => setBindSearch('')}
                  style={{
                    position: 'absolute',
                    right: 6,
                    top: '50%',
                    transform: 'translateY(-50%)',
                    width: 22,
                    height: 22,
                    padding: 0,
                  }}
                >
                  <X size={12} />
                </button>
              )}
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
                        borderRadius: 'var(--radius-control)',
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
                            borderRadius: 'var(--radius-pill)',
                            background: 'var(--surface-chip)',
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
                            const activePurpose: WakePurpose = bindSyncEnabled ? 'office' : bindPurpose;
                            const currentBoundId = bindByPurpose[activePurpose] || (activePurpose === 'office' ? bindPickerPresence.value!.sessionId : '');
                            const isBound = currentBoundId === s.sessionId;
                            const isBusy = bindingSessionId === s.sessionId;
                            return (
                              <button
                                key={s.sessionId}
                                className="composer-chip"
                                disabled={isBusy}
                                title={`${s.title}\n${s.sessionId}`}
                                onClick={async () => {
                                  setBindingSessionId(s.sessionId);
                                  const ok = await onBindSession(bindPickerPresence.value!.id, s.sessionId, ws.path, activePurpose);
                                  setBindingSessionId(null);
                                  if (ok) {
                                    if (bindSyncEnabled) {
                                      setBindByPurpose({ office: s.sessionId, garden: s.sessionId, media: s.sessionId });
                                      closeBindPicker();
                                    } else {
                                      setBindByPurpose((prev) => ({ ...prev, [activePurpose]: s.sessionId }));
                                    }
                                  }
                                }}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 10,
                                  padding: '7px 10px',
                                  borderRadius: 'var(--radius-control)',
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

      {/* ⚠️ 2026-12-09 新增：改派成员选择器。
          原先点「改派」直接盲转给成员列表里的下一个人，没有任何选择余地。 */}
      {reassignPresence.present && reassignPresence.value && (
        <div
          className="modal-scrim backdrop-in"
          data-closing={reassignPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-labelledby="uc-reassign-title"
          onClick={(e) => {
            if (e.target === e.currentTarget && !taskActing) setReassignTask(null);
          }}
          style={{ position: 'fixed', inset: 0, zIndex: 'var(--z-modal)', display: 'flex', alignItems: 'center', justifyContent: 'center' }}
        >
          <div
            className="glass-island-strong modal-pop"
            style={{ width: 320, maxWidth: '86vw', padding: 16, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div id="uc-reassign-title" style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
              改派任务给谁？
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
              {reassignPresence.value.title}
              <br />
              <span style={{ color: 'var(--text-muted)' }}>当前负责人：{reassignPresence.value.assignee}</span>
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6, maxHeight: 240, overflowY: 'auto' }}>
              {members.length === 0 ? (
                <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '8px 4px', textAlign: 'center' }}>
                  当前没有可改派的成员
                </div>
              ) : (
                members.map((m) => {
                  const activeTask = reassignPresence.value!;
                  const isCurrent = m.name === activeTask.assignee || m.id === activeTask.assignee;
                  return (
                    <button
                      key={m.id}
                      type="button"
                      className="ghost-btn"
                      disabled={taskActing || isCurrent}
                      onClick={() => {
                        if (taskActing) return;
                        setTaskActing(true);
                        onTaskAction(activeTask.id, 'reassign', m.id);
                        setTaskActing(false);
                        setReassignTask(null);
                      }}
                      style={{
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        padding: '7px 10px',
                        fontSize: 12.5,
                        minHeight: 32,
                        textAlign: 'left',
                      }}
                    >
                      <span>{m.name}</span>
                      {isCurrent && (
                        <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>当前负责人</span>
                      )}
                    </button>
                  );
                })
              )}
            </div>
            <button
              type="button"
              className="ghost-btn"
              disabled={taskActing}
              onClick={() => setReassignTask(null)}
              style={{ padding: '6px 12px', fontSize: 12, minHeight: 30 }}
            >
              取消
            </button>
          </div>
        </div>
      )}

      {/* ⚠️ 2026-12-09 新增：收口二次确认。收口会结束任务，不可撤销。 */}
      {overPresence.present && overPresence.value && (
        <div
          className="modal-scrim backdrop-in"
          data-closing={overPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-labelledby="uc-over-title"
          onClick={(e) => {
            if (e.target === e.currentTarget && !taskActing) setOverTask(null);
          }}
          style={{ position: 'fixed', inset: 0, zIndex: 'var(--z-modal)', display: 'flex', alignItems: 'center', justifyContent: 'center' }}
        >
          <div
            className="glass-island-strong modal-pop"
            style={{ width: 320, maxWidth: '86vw', padding: 16, display: 'flex', flexDirection: 'column', gap: 10 }}
          >
            <div id="uc-over-title" style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
              确认收口这个任务？
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
              {overPresence.value.title}
              <br />
              <span style={{ color: 'var(--text-muted)' }}>负责人：{overPresence.value.assignee} · 收口后不可撤销</span>
            </div>
            <div style={{ display: 'flex', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={taskActing}
                onClick={() => setOverTask(null)}
                style={{ flex: 1, padding: '6px 12px', fontSize: 12, minHeight: 32 }}
              >
                取消
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={taskActing}
                onClick={() => {
                  if (taskActing) return;
                  const activeOver = overPresence.value!;
                  setTaskActing(true);
                  onTaskAction(activeOver.id, 'over');
                  setTaskActing(false);
                  setOverTask(null);
                }}
                style={{ flex: 1, padding: '6px 12px', fontSize: 12, minHeight: 32 }}
              >
                {taskActing ? '处理中…' : '确认收口'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
