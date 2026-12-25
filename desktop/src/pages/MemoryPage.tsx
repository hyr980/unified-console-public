import { useEffect, useMemo, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import {
  Activity,
  ChevronDown,
  ChevronUp,
  Clock,
  ExternalLink,
  History,
  Lock,
  PanelRightClose,
  PanelRightOpen,
  Paperclip,
  RotateCcw,
  Search,
  SlidersHorizontal,
  Sparkles,
  X,
} from 'lucide-react';
import {
  fetchEpisodicItems,
  fetchEventAnchors,
  fetchItemHistory,
  fetchMemoryItemDetail,
  fetchHandoverItems,
  fetchPoolItems,
  fetchUnifiedRecallStatus,
  fetchRecallHostSettings,
  restoreItemHistory,
  saveRecallHostSetting,
  openExternalPath,
  requestBackend,
  saveMemoryLifecycleConfig,
  triggerMemoryMaintTask,
} from '../api/client';
import type {
  EpisodicItem,
  EventAnchorItem,
  GraphMemoryEdge,
  GraphMemoryNode,
  HandoverItem,
  ItemHistoryEntry,
  MemoryRuntimeMetrics,
  OfficeMember,
  PermanentMemo,
  PoolKind,
  PoolMemoryItem,
  UnifiedRecallStatus,
} from '../api/types';
import { DatabaseManagerPanel } from '../components/DatabaseManagerPanel';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { VectorGraphView } from '../components/VectorGraphView';

function formatHours(h: number): string {
  if (!Number.isFinite(h) || h <= 0) return '0h';
  return `${h.toFixed(1)}h`;
}

function formatSessionDuration(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '0m';
  const totalMin = Math.floor(ms / 60000);
  const h = Math.floor(totalMin / 60);
  const m = totalMin % 60;
  return h > 0 ? `${h}h ${m}m` : `${m}m`;
}

interface MemoryPageProps {
  navCollapsed: boolean;
  initialPermanentMember?: OfficeMember['id'] | null;
  members: OfficeMember[];
  permanentMemos: PermanentMemo[];
  graphNodes: GraphMemoryNode[];
  graphEdges: GraphMemoryEdge[];
  runtimeMetrics: MemoryRuntimeMetrics;
  onUpdateRuntimeMetrics: (next: MemoryRuntimeMetrics) => void;
  onNotify: (msg: string) => void;
}

const POOL_KIND_LABELS: Record<PoolKind, string> = {
  pitfall: '踩坑',
  work: '进展',
  fact: '事实',
  todo: '待办',
  rule: '规则',
  said: '原话',
};

const POOL_KINDS: PoolKind[] = ['pitfall', 'work', 'fact', 'todo', 'rule', 'said'];

// 维护任务：字段照 `rust/crates/console-memory/src/tasks.rs` 的 `get_task`（GET /tasks 的
// `tasks[]` 就是这个形状）。state 的取值见 tasks.rs：claimable / in_progress / pending_apply /
// done / failed / cancelled。
interface MaintTask {
  id: string;
  kind: string;
  state: string;
  total: number;
  createdAt: number;
  finishedAt?: number | null;
  error?: string | null;
}

const MAINT_KIND_LABELS: Record<string, string> = {
  extract: '原话提炼',
  digest: '竞争档消化',
  dream: '静态层做梦',
};

// 历史版本：形状照 `rust/crates/console-memory/src/buckets.rs:475` 的 `list_versions`
// （current 取 memos 表，history 取 memos_history 表）。
interface MemoVersion {
  version: number;
  topic: string;
  content: string;
  status: string;
  archivedAt?: number;
  reason?: string | null;
}

const MAINT_STATE_LABELS: Record<string, string> = {
  claimable: '待领取',
  in_progress: '进行中',
  pending_apply: '待落库',
  done: '已完成',
  failed: '失败',
  cancelled: '已取消',
};

function formatMaintTime(ms: number): string {
  if (!Number.isFinite(ms) || ms <= 0) return '';
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, '0');
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

async function fetchMaintTasks(): Promise<{ ok: boolean; tasks: MaintTask[]; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; tasks?: MaintTask[]; error?: string }>('memory', '/tasks', {
    timeoutMs: 4000,
  });
  if (!res.ok) return { ok: false, tasks: [], error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  const tasks = Array.isArray(res.data?.tasks) ? res.data!.tasks : [];
  return { ok: true, tasks };
}

async function restoreMemoVersion(
  which: 'user' | 'agent',
  memoId: number,
  version: number,
  owner: string,
): Promise<{ ok: boolean; version?: number; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; version?: number; error?: string }>(
    'memory',
    `/bucket/${which}/restore?agent=${encodeURIComponent(owner)}`,
    { method: 'POST', body: { id: memoId, version }, withInternalToken: true, timeoutMs: 5000 },
  );
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  }
  return { ok: true, version: res.data?.version };
}

async function fetchMemoVersions(
  which: 'user' | 'agent',
  memoId: number,
  owner: string,
): Promise<{ ok: boolean; currentVersion?: number; history: MemoVersion[]; error?: string }> {
  const res = await requestBackend<{
    ok?: boolean;
    current?: { version?: number };
    history?: MemoVersion[];
    error?: string;
  }>('memory', `/bucket/${which}/versions?agent=${encodeURIComponent(owner)}&id=${memoId}`, {
    withInternalToken: true,
    timeoutMs: 4000,
  });
  if (!res.ok || res.data?.ok === false) {
    return { ok: false, history: [], error: res.data?.error ?? res.error ?? `HTTP ${res.status}` };
  }
  return {
    ok: true,
    currentVersion: typeof res.data?.current?.version === 'number' ? res.data.current.version : undefined,
    history: Array.isArray(res.data?.history) ? res.data!.history : [],
  };
}

export function MemoryPage({
  navCollapsed,
  initialPermanentMember,
  members,
  permanentMemos,
  graphNodes,
  graphEdges,
  runtimeMetrics,
  onUpdateRuntimeMetrics,
  onNotify,
}: MemoryPageProps) {
  const [subView, setSubView] = useState<'graph' | 'pool' | 'handover' | 'episodic' | 'database'>('graph');
  const [poolItems, setPoolItems] = useState<PoolMemoryItem[]>([]);
  const [handoverItems, setHandoverItems] = useState<HandoverItem[]>([]);
  const [eventAnchors, setEventAnchors] = useState<EventAnchorItem[]>([]);
  const [episodicItems, setEpisodicItems] = useState<EpisodicItem[]>([]);
  const [recallStatus, setRecallStatus] = useState<UnifiedRecallStatus | null>(null);
  const [recallCfgOpen, setRecallCfgOpen] = useState(false);
  // ⚠️ 2026-12-09：后端真实总数（/list?categories=1 的 n）。items 只拉了每类目 50 条，
  //    成员卡要显示真实总数而不是「已拉取条数」（实测 dsh-vrchatwork 146 条只返 50）。
  const [handoverTotals, setHandoverTotals] = useState<Record<string, number>>({});
  const [handoverTotal, setHandoverTotal] = useState(0);

  // Refresh only the visible list, not the graph projection. Do not replace
  // previous results on a temporary outage or after leaving the tab.
  useEffect(() => {
    if (subView === 'graph' || subView === 'database') return;
    let cancelled = false;
    let inFlight = false;
    const refresh = async () => {
      if (cancelled || inFlight || document.hidden) return;
      inFlight = true;
      try {
        if (subView === 'pool') {
          // ⚠️ 2026-12-09：后端 pool.rs:156 是 clamp(1,200)，实测传 300 只返 200 条。
          //    原先这里传 300 属于「要了拿不到」，改成跟后端上限一致的 200。
          //    想真拿到 300 条得放开后端上限（那条留给老大定，没擅自改）。
          const result = await fetchPoolItems(200);
          if (!cancelled && result.live) setPoolItems(result.items);
        } else if (subView === 'handover') {
          const result = await fetchHandoverItems();
          if (!cancelled && result.live) {
            setHandoverItems(result.items);
            setHandoverTotals(result.totals);
            setHandoverTotal(result.total);
          }
        } else if (subView === 'episodic') {
          const [evRes, epRes, rcRes] = await Promise.all([
            fetchEventAnchors({ limit: 200 }),
            fetchEpisodicItems({ includeOthers: true, limit: 200 }),
            fetchUnifiedRecallStatus(),
          ]);
          if (!cancelled) {
            if (evRes.live) setEventAnchors(evRes.events);
            if (epRes.live) setEpisodicItems(epRes.items);
            if (rcRes.live && rcRes.status) setRecallStatus(rcRes.status);
          }
        }
      } finally {
        inFlight = false;
      }
    };
    const refreshOnReturn = () => { void refresh(); };
    refreshOnReturn();
    window.addEventListener('focus', refreshOnReturn);
    document.addEventListener('visibilitychange', refreshOnReturn);
    return () => {
      cancelled = true;
      window.removeEventListener('focus', refreshOnReturn);
      document.removeEventListener('visibilitychange', refreshOnReturn);
    };
  }, [subView]);
  // 默认收起：展开态 268px 浮岛会盖住图谱左上角一片节点（老大 2026-12-09 指出）。
  // 形态对齐右侧永久层：收起是胶囊按钮，展开是浮岛/侧栏。
  //
  // ⚠️ 折叠偏好持久化（W3C APG disclosure 的做法）：用户收起一次就该一直收着，
  //    否则每次开页面它又弹出来挡住图谱，等于「收起」这个动作白做了。
  //    key 带布局版本号 —— 以后改浮岛形态时，旧偏好自动作废不会错配。
  const METRICS_PREF_KEY = 'uc.memory.metricsExpanded.v1';
  const [metricsExpanded, setMetricsExpanded] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(METRICS_PREF_KEY) === '1';
    } catch {
      // 沙箱/隐私模式下 localStorage 可能不可用，退回默认收起，不阻断渲染
      return false;
    }
  });
  const toggleMetrics = () => {
    setMetricsExpanded((prev) => {
      const next = !prev;
      try {
        window.localStorage.setItem(METRICS_PREF_KEY, next ? '1' : '0');
      } catch {
        // 存不了就只在本次会话内生效，不报错打断用户
      }
      return next;
    });
  };
  const [sinkDraft, setSinkDraft] = useState(runtimeMetrics.sinkPct);
  // ⚠️ 2026-12-09：条数输入存**文本**草稿而不是数字。
  // 数字 state 没法表达「用户刚清空」这个中间态，只能在 onChange 里强行补值，
  // 结果就是删一个字符就弹回 100。改成保存时才解析 + 校验。
  const [needText, setNeedText] = useState(String(runtimeMetrics.refineNoteCount));
  const [savingCfg, setSavingCfg] = useState(false);
  const needParsed = Number(needText);
  const needInvalid =
    needText.trim() === '' || !Number.isInteger(needParsed) || needParsed < 10 || needParsed > 500;

  // ⚠️ 2026-12-09 修：草稿只跟随后端值「真的变了」的那一刻，不跟随后端对象的身份。
  // 原先依赖 [runtimeMetrics.sinkPct, refineNoteCount]：父组件每 4s 轮询都
  // setMemoryMetrics(新对象)，一旦后端返回值跟草稿不一致（比如拖到一半还没保存、
  // 或保存失败），effect 就会把用户正拖着的滑块静默弹回旧值。
  // 现在记下上次同步过的后端值，只有它变了才覆盖草稿 —— 用户拖动期间后端不变 ⇒ 不冲。
  const syncedMetricsRef = useRef({
    sinkPct: runtimeMetrics.sinkPct,
    refineNoteCount: runtimeMetrics.refineNoteCount,
  });
  useEffect(() => {
    const prev = syncedMetricsRef.current;
    if (prev.sinkPct !== runtimeMetrics.sinkPct) {
      syncedMetricsRef.current.sinkPct = runtimeMetrics.sinkPct;
      setSinkDraft(runtimeMetrics.sinkPct);
    }
    if (prev.refineNoteCount !== runtimeMetrics.refineNoteCount) {
      syncedMetricsRef.current.refineNoteCount = runtimeMetrics.refineNoteCount;
      setNeedText(String(runtimeMetrics.refineNoteCount));
    }
  }, [runtimeMetrics.sinkPct, runtimeMetrics.refineNoteCount]);

  // Right Permanent-Layer Island
  const [permOpen, setPermOpen] = useState(true);
  const [permSharedMode, setPermSharedMode] = useState(false);
  const [selectedMemberId, setSelectedMemberId] = useState<OfficeMember['id'] | null>(
    initialPermanentMember ?? members[0]?.id ?? null,
  );
  const [recallHostSettings, setRecallHostSettings] = useState<Record<string, boolean> | null>(null);
  const [recallSwitchPending, setRecallSwitchPending] = useState(false);
  const canToggleRecall = selectedMemberId !== null && ['codex', 'fish', 'antigravity'].includes(selectedMemberId);
  useEffect(() => {
    if (!permOpen || permSharedMode || !canToggleRecall) return;
    let cancelled = false;
    const load = () => {
      void fetchRecallHostSettings().then((value) => {
        if (!cancelled && value !== null) setRecallHostSettings(value);
      });
    };
    load();
    window.addEventListener('focus', load);
    return () => {
      cancelled = true;
      window.removeEventListener('focus', load);
    };
  }, [permOpen, permSharedMode, selectedMemberId, canToggleRecall]);

  const toggleMemberRecall = async () => {
    if (!selectedMemberId || !canToggleRecall || recallSwitchPending) return;
    const id = selectedMemberId;
    const currentSettings = recallHostSettings ?? (await fetchRecallHostSettings()) ?? {};
    const nextEnabled = currentSettings[id] !== true;
    const memberLabel = members.find((m) => m.id === id)?.name ?? id;
    setRecallSwitchPending(true);
    setRecallHostSettings({ ...currentSettings, [id]: nextEnabled });
    try {
      const result = await saveRecallHostSetting(id, nextEnabled);
      if (result.members) {
        setRecallHostSettings(result.members);
        onNotify(`已${nextEnabled ? '开启' : '关闭'} ${memberLabel} 的被动召回（下一轮生效）`);
      } else {
        setRecallHostSettings(currentSettings);
        onNotify(result.error ?? '被动召回设置保存失败');
      }
    } finally {
      setRecallSwitchPending(false);
    }
  };
  // ⚠️ 2026-12-09：存 uid（owner:id）不用裸 id，避免跨桶撞号
  const [historyMemoId, setHistoryMemoId] = useState<string | null>(null);
  const [maintOpen, setMaintOpen] = useState(false);
  const maintPresence = usePresence(maintOpen, 180);
  const [activeReaderNode, setActiveReaderNode] = useState<GraphMemoryNode | null>(null);
  const readerPresence = usePresence(activeReaderNode, 175);
  const [readerHistoryOpen, setReaderHistoryOpen] = useState(false);
  const [readerHistoryLoading, setReaderHistoryLoading] = useState(false);
  const [readerHistoryError, setReaderHistoryError] = useState<string | null>(null);
  const [readerHistoryVersions, setReaderHistoryVersions] = useState<ItemHistoryEntry[]>([]);
  const [readerHistoryCurrentVer, setReaderHistoryCurrentVer] = useState<number | null>(null);
  const [readerHistoryExpandedId, setReaderHistoryExpandedId] = useState<number | null>(null);
  const [readerRestoringId, setReaderRestoringId] = useState<number | null>(null);

  useEffect(() => {
    setReaderHistoryOpen(false);
    setReaderHistoryVersions([]);
    setReaderHistoryError(null);
    setReaderHistoryCurrentVer(null);
    setReaderHistoryExpandedId(null);
  }, [activeReaderNode?.id]);

  async function loadReaderItemHistory(itemId: number) {
    setReaderHistoryLoading(true);
    setReaderHistoryError(null);
    const domain = itemId >= 1_000_000 ? 'handover' : 'memory';
    const res = await fetchItemHistory(itemId, domain, 30);
    setReaderHistoryLoading(false);
    if (res.ok && res.data?.ok) {
      setReaderHistoryVersions(res.data.versions ?? []);
      setReaderHistoryCurrentVer(res.data.current?.version ?? null);
    } else {
      setReaderHistoryError(res.error || '历史版本加载失败');
    }
  }

  async function handleRestoreReaderHistory(entry: ItemHistoryEntry, restoreMergedSources: boolean) {
    setReaderRestoringId(entry.historyId);
    try {
      const domain = entry.itemId >= 1_000_000 ? 'handover' : 'memory';
      const res = await restoreItemHistory(entry.itemId, {
        historyId: entry.historyId,
        expectedVersion: readerHistoryCurrentVer ?? undefined,
        restoreMergedSources,
        domain,
        reason: `从记忆阅读弹窗回滚至历史快照 #${entry.historyId} (v${entry.version})`,
      });
      if (res.ok && res.data?.ok) {
        const revived = res.data.revivedSources?.length ?? 0;
        onNotify(
          `#${entry.itemId} 已恢复至旧 v${entry.version} 内容（现 v${res.data.newVersion}${revived > 0 ? `，同时恢复 ${revived} 条源记忆` : ''}）`,
        );
        setActiveReaderNode((prev) =>
          prev && prev.id === entry.itemId
            ? { ...prev, title: entry.title, markdown: entry.body, category: entry.category || prev.category }
            : prev,
        );
        await loadReaderItemHistory(entry.itemId);
      } else {
        onNotify(`回滚失败：${res.error || res.data?.error || '版本可能已变化'}`);
      }
    } finally {
      setReaderRestoringId(null);
    }
  }

  // 维护任务列表：真实数据来自 GET /tasks，不再有硬编码演示记录。
  const [maintTasks, setMaintTasks] = useState<MaintTask[]>([]);
  const [maintLoading, setMaintLoading] = useState(false);
  const [maintError, setMaintError] = useState<string | null>(null);

  // 永久层历史版本：真实数据来自 GET /bucket/:which/versions。
  const [histVersions, setHistVersions] = useState<MemoVersion[] | null>(null);
  const [histCurrentVersion, setHistCurrentVersion] = useState<number | null>(null);
  const [histLoading, setHistLoading] = useState(false);
  const [histError, setHistError] = useState<string | null>(null);
  const [pendingRestore, setPendingRestore] = useState<{ memo: PermanentMemo; version: MemoVersion } | null>(null);
  const restorePresence = usePresence(pendingRestore, 175);
  const [restoring, setRestoring] = useState(false);
  // 恢复成功后后端库里已换成正文本，但父组件的 permanentMemos 不会立刻重拉，
  // 这里用本地覆盖显示刚写进去的那份内容，避免面板继续展示旧正文。
  // ⚠️ 2026-12-09：键用 uid（owner:id）不用裸 id —— user 桶和 agent 桶的 id 各自从 1 起，
  //    裸 id 撞号时会把 A 桶的正文显示到 B 桶条目上。调后端仍用 memo.id（真 id）。
  //    version 允许 null：后端 restore 响应没带版本号时如实标「未知」，不猜一个数出来。
  const [memoOverrides, setMemoOverrides] = useState<Record<string, { content: string; version: number | null }>>({});

  // 打开维护面板或展开运行仪表盘时拉取统一召回状态（只读）。
  useEffect(() => {
    if (!maintOpen && !metricsExpanded) return;
    let cancelled = false;
    void fetchUnifiedRecallStatus().then((r) => {
      if (!cancelled && r.live && r.status) setRecallStatus(r.status);
    });
    return () => {
      cancelled = true;
    };
  }, [maintOpen, metricsExpanded]);

  // 打开维护面板时拉一次真实的维护任务列表（GET /tasks）。
  useEffect(() => {
    if (!maintOpen) {
      return;
    }
    let cancelled = false;
    setMaintLoading(true);
    setMaintError(null);
    void (async () => {
      const r = await fetchMaintTasks();
      if (cancelled) return;
      setMaintLoading(false);
      if (r.ok) {
        setMaintTasks(r.tasks);
        setMaintError(null);
      } else {
        // 失败不清空上一次拿到的真实列表，但要如实标出这是旧数据。
        setMaintError(r.error ?? '维护任务读取失败');
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [maintOpen]);

  async function reloadMaintTasks() {
    setMaintLoading(true);
    setMaintError(null);
    const r = await fetchMaintTasks();
    setMaintLoading(false);
    if (r.ok) setMaintTasks(r.tasks);
    else setMaintError(r.error ?? '维护任务读取失败');
  }

  // 展开某个永久条目的历史版本时，拉真实版本表（GET /bucket/:which/versions）。
  useEffect(() => {
    if (historyMemoId === null) {
      setHistVersions(null);
      setHistError(null);
      setHistLoading(false);
      setHistCurrentVersion(null);
      return;
    }
    const memo = permanentMemos.find((m) => m.uid === historyMemoId);
    if (!memo) {
      setHistVersions(null);
      return;
    }
    const which: 'user' | 'agent' = memo.owner === 'shared' ? 'user' : 'agent';
    const ownerAgent = which === 'user' ? (members[0]?.id ?? 'unclaimed') : memo.owner;
    let cancelled = false;
    setHistLoading(true);
    setHistError(null);
    setHistVersions(null);
    void (async () => {
      const r = await fetchMemoVersions(which, memo.id, ownerAgent);
      if (cancelled) return;
      setHistLoading(false);
      if (r.ok) {
        setHistVersions(r.history);
        setHistCurrentVersion(r.currentVersion ?? null);
      } else {
        setHistError(r.error ?? '历史版本读取失败');
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [historyMemoId, permanentMemos, members]);

  async function handleConfirmRestore() {
    if (!pendingRestore || restoring) return;
    const { memo, version } = pendingRestore;
    const which: 'user' | 'agent' = memo.owner === 'shared' ? 'user' : 'agent';
    const ownerAgent = which === 'user' ? (members[0]?.id ?? 'unclaimed') : memo.owner;
    setRestoring(true);
    const r = await restoreMemoVersion(which, memo.id, version.version, ownerAgent);
    setRestoring(false);
    if (!r.ok) {
      // ⚠️ 2026-12-09 修：失败后必须关掉确认弹窗。
      // 原先只弹通知、弹窗留着 ⇒ 用户以为没点中会接着点「确认恢复」，
      // 而后端 restore 是破坏性的（每次都先 archive_history 归档当前正文再写回），
      // 反复失败会堆出一串无用的归档版本。要重试得重新从历史列表里选一遍。
      setPendingRestore(null);
      onNotify(`恢复失败：${r.error || '记忆库离线'}（未改动当前正文，可重新选择版本再试）`);
      return;
    }
    // ⚠️ 2026-12-09 修：成功后用后端返回的版本号，不再拿 version.version+1 猜。
    // 后端写回的是「归档当前正文之后」生成的新版本，r.version 缺失时猜出来的数会跟
    // 界面上「当前 v?」对不上，反而让用户以为版本错乱。
    setMemoOverrides((prev) => ({
      ...prev,
      [memo.uid]: { content: version.content, version: r.version ?? null },
    }));
    onNotify(`已将「${memo.topic}」恢复到 v${version.version}（当前 v${r.version ?? '未知'}）`);
    setPendingRestore(null);
    setHistoryMemoId(null);
  }

  // Pool filter & sort state
  const [selectedKinds, setSelectedKinds] = useState<PoolKind[]>([]);
  const [sortBy, setSortBy] = useState<'heat' | 'time'>('heat');
  const [poolSearch, setPoolSearch] = useState('');
  const [expandedPoolId, setExpandedPoolId] = useState<number | null>(null);
  const redlineRef = useRef<HTMLDivElement | null>(null);

  // Handover filter state (by Agent member card + workspace, sorted by time desc)
  const [handoverAgent, setHandoverAgent] = useState<'all' | HandoverItem['authorId']>('all');
  const [handoverWs, setHandoverWs] = useState<string>('all');
  const [handoverSearch, setHandoverSearch] = useState('');

  // Episodic & Event Anchor filter state
  const [episodicMode, setEpisodicMode] = useState<'events' | 'items'>('events');
  const [eventStatusFilter, setEventStatusFilter] = useState<'all' | 'active' | 'dormant'>('all');
  const [episodicOwnerFilter, setEpisodicOwnerFilter] = useState<string>('all');
  const [episodicVisFilter, setEpisodicVisFilter] = useState<'all' | 'shared_read' | 'private_only'>('all');
  const [episodicSearch, setEpisodicSearch] = useState('');
  const [expandedEventId, setExpandedEventId] = useState<string | null>(null);
  const [expandedEpisodicId, setExpandedEpisodicId] = useState<number | null>(null);

  useEffect(() => {
    if (initialPermanentMember) {
      setPermOpen(true);
      setPermSharedMode(false);
      setSelectedMemberId(initialPermanentMember);
    }
  }, [initialPermanentMember]);

  // ⚠️ 2026-12-09 修：Esc 按层级只关最上层。
  // 原先只有 activeReaderNode 挂监听、且不分层级 —— 恢复确认弹窗叠在阅读弹窗上时
  // 按 Esc 关的是阅读弹窗（先注册的那个），确认弹窗留在屏幕上；
  // 单独开确认弹窗时更是完全没反应（它压根没挂 Esc）。
  // 层级：恢复确认（破坏性，要按 Esc 等同取消）> 阅读弹窗。
  const anyModalOpen = Boolean(pendingRestore || activeReaderNode || maintOpen);
  useEffect(() => {
    if (!anyModalOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      if (pendingRestore) {
        if (!restoring) setPendingRestore(null);
      } else if (activeReaderNode) {
        setActiveReaderNode(null);
      } else if (maintOpen) {
        setMaintOpen(false);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [anyModalOpen, pendingRestore, activeReaderNode, maintOpen, restoring]);

  const visiblePermanentMemos = useMemo(() => {
    if (permSharedMode) return permanentMemos.filter((m) => m.owner === 'shared');
    if (!selectedMemberId) return [];
    return permanentMemos.filter((m) => m.owner === selectedMemberId);
  }, [permanentMemos, permSharedMode, selectedMemberId]);

  const filteredPool = useMemo(() => {
    const q = poolSearch.trim().toLowerCase();
    const list = poolItems.filter((item) => {
      if (selectedKinds.length > 0 && !selectedKinds.includes(item.kind)) return false;
      if (
        q &&
        !item.text.toLowerCase().includes(q) &&
        !item.workspace.toLowerCase().includes(q) &&
        !item.authorName.toLowerCase().includes(q)
      ) {
        return false;
      }
      return true;
    });
    return [...list].sort((a, b) => (sortBy === 'heat' ? b.heat - a.heat : b.ts - a.ts || b.id - a.id));
  }, [poolItems, selectedKinds, sortBy, poolSearch]);

  const handoverAgentCounts = useMemo(() => {
    // all 用后端真实总数；按作者的计数后端没提供，只能从已拉取的那批算（每类目 50 条）
    const map: Record<string, number> = { all: handoverTotal || handoverItems.length };
    for (const h of handoverItems) {
      map[h.authorId] = (map[h.authorId] ?? 0) + 1;
    }
    return map;
  }, [handoverItems, handoverTotal]);

  const handoverWorkspaces = useMemo(() => {
    const counts = new Map<string, number>();
    for (const h of handoverItems) {
      if (handoverAgent !== 'all' && h.authorId !== handoverAgent) continue;
      counts.set(h.workspace, (counts.get(h.workspace) ?? 0) + 1);
    }
    // ⚠️ 2026-12-09：成员卡数字改用后端真实 n（handoverTotals），
    //    原来用已拉取条数 ⇒ dsh-vrchatwork 后端 146 条只显示 50。
    //    只在「全部作者」时用真实总数；选了某个作者后后端没给按作者的总数，仍用已拉取数。
    return Array.from(counts.entries())
      .map(([ws, loaded]) => [ws, handoverAgent === 'all' ? (handoverTotals[ws] ?? loaded) : loaded] as [string, number])
      .sort((a, b) => b[1] - a[1]);
  }, [handoverItems, handoverAgent, handoverTotals]);

  const filteredHandovers = useMemo(() => {
    const q = handoverSearch.trim().toLowerCase();
    return handoverItems
      .filter((h) => {
        if (handoverAgent !== 'all' && h.authorId !== handoverAgent) return false;
        if (handoverWs !== 'all' && h.workspace !== handoverWs) return false;
        if (
          q &&
          !h.title.toLowerCase().includes(q) &&
          !h.summary.toLowerCase().includes(q) &&
          !h.workspace.toLowerCase().includes(q)
        ) {
          return false;
        }
        return true;
      })
      .sort((a, b) => (b.ts !== a.ts ? b.ts - a.ts : b.id - a.id));
  }, [handoverItems, handoverAgent, handoverWs, handoverSearch]);

  const filteredEventAnchors = useMemo(() => {
    const q = episodicSearch.trim().toLowerCase();
    return eventAnchors.filter((ev) => {
      if (eventStatusFilter !== 'all' && ev.status !== eventStatusFilter) return false;
      if (
        q &&
        !ev.title.toLowerCase().includes(q) &&
        !ev.workspaceKey.toLowerCase().includes(q) &&
        !ev.cues.some((c) => c.toLowerCase().includes(q))
      ) {
        return false;
      }
      return true;
    });
  }, [eventAnchors, eventStatusFilter, episodicSearch]);

  const filteredEpisodicItems = useMemo(() => {
    const q = episodicSearch.trim().toLowerCase();
    return episodicItems.filter((it) => {
      if (episodicOwnerFilter !== 'all' && it.ownerAgentId !== episodicOwnerFilter) return false;
      if (episodicVisFilter !== 'all' && it.visibility !== episodicVisFilter) return false;
      if (
        q &&
        !it.title.toLowerCase().includes(q) &&
        !it.body.toLowerCase().includes(q) &&
        !it.ownerAgentId.toLowerCase().includes(q) &&
        !it.workspaceKey.toLowerCase().includes(q) &&
        !it.cues.some((c) => c.toLowerCase().includes(q))
      ) {
        return false;
      }
      return true;
    });
  }, [episodicItems, episodicOwnerFilter, episodicVisFilter, episodicSearch]);

  async function openHandoverReader(h: HandoverItem) {
    const baseNode: GraphMemoryNode = {
      id: h.id,
      title: h.title,
      category: `交接 · ${h.workspace}`,
      date: h.date,
      heat: 100,
      tier: 'hot',
      x: 0.5,
      y: 0.5,
      cluster: 0,
      markdown: h.summary ? `# ${h.title}\n\n${h.summary}` : `# ${h.title}`,
      attachments: [],
    };
    setActiveReaderNode(baseNode);
    const detail = await fetchMemoryItemDetail(h.id);
    if (detail) {
      setActiveReaderNode((prev) =>
        prev && prev.id === h.id
          ? {
              ...prev,
              markdown: detail.markdown ?? prev.markdown,
              attachments: detail.attachments ?? prev.attachments,
            }
          : prev,
      );
    }
  }

  // 用 ?? 而非 ||：后端真返回 0（沉降阈值关掉）时不能被静默当成默认 30。
  const sinkPct = runtimeMetrics.sinkPct ?? 30;
  const highHeatPool = useMemo(() => filteredPool.filter((i) => i.heat >= sinkPct), [filteredPool, sinkPct]);
  const lowHeatPool = useMemo(() => filteredPool.filter((i) => i.heat < sinkPct), [filteredPool, sinkPct]);

  function toggleKind(k: PoolKind) {
    setSelectedKinds((prev) => (prev.includes(k) ? prev.filter((x) => x !== k) : [...prev, k]));
  }

  async function handleOpenAttachment(path: string, name: string) {
    const opened = await openExternalPath(path);
    onNotify(opened ? `已外部打开 ${name}` : `预览模式：将外部打开 ${name}`);
  }

  return (
    <div style={{ position: 'fixed', inset: 0, zIndex: 'var(--z-page)', pointerEvents: 'none' }}>
      {/* Top-Center Floating Sub-View Switcher with Smooth Sliding Pill */}
      <div
        className="glass-island enter-top-center"
        style={{
          position: 'fixed',
          top: 48,
          left: '50%',
          transform: 'translateX(-50%)',
          padding: 4,
          borderRadius: 'var(--radius-pill)',
          display: 'inline-flex',
          alignItems: 'center',
          gap: 3,
          zIndex: 'var(--z-view-switch)',
          pointerEvents: 'auto',
        }}
      >
        <div role="tablist" aria-label="记忆库视图" style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}>
          <div
            style={{
              position: 'absolute',
              top: 0,
              bottom: 0,
              left:
                subView === 'graph'
                  ? '0%'
                  : subView === 'pool'
                    ? '20%'
                    : subView === 'handover'
                      ? '40%'
                      : subView === 'episodic'
                        ? '60%'
                        : '80%',
              width: '20%',
              borderRadius: 'var(--radius-pill)',
              background: 'var(--surface-chip-active)',
              boxShadow: 'inset 0 1px 0 var(--specular-top)',
              transition: 'left 0.26s var(--spring)',
              pointerEvents: 'none',
            }}
          />
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'graph'}
            className="segmented-btn composer-chip"
            style={{ width: 72, whiteSpace: 'nowrap', position: 'relative', zIndex: 'var(--z-content)', color: subView === 'graph' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('graph')}
          >
            向量图谱
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'pool'}
            className="segmented-btn composer-chip"
            style={{ width: 72, whiteSpace: 'nowrap', position: 'relative', zIndex: 'var(--z-content)', color: subView === 'pool' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('pool')}
          >
            竞争档
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'handover'}
            className="segmented-btn composer-chip"
            style={{ width: 72, whiteSpace: 'nowrap', position: 'relative', zIndex: 'var(--z-content)', color: subView === 'handover' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('handover')}
          >
            交接
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'episodic'}
            className="segmented-btn composer-chip"
            style={{ width: 72, whiteSpace: 'nowrap', position: 'relative', zIndex: 'var(--z-content)', color: subView === 'episodic' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('episodic')}
          >
            情景
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'database'}
            className="segmented-btn composer-chip"
            style={{ width: 72, whiteSpace: 'nowrap', position: 'relative', zIndex: 'var(--z-content)', color: subView === 'database' ? 'var(--text-primary)' : 'var(--text-secondary)' }}
            onClick={() => setSubView('database')}
          >
            数据库
          </button>
        </div>

        <button
          type="button"
          className={`icon-btn composer-chip ${maintOpen ? 'active' : ''}`}
          style={{ width: 28, height: 28, borderRadius: 999 }}
          aria-label="消化与做梦维护任务"
          aria-expanded={maintOpen}
          aria-controls="uc-maint-panel"
          title="消化与做梦维护任务"
          onClick={() => setMaintOpen((v) => !v)}
        >
          <Sparkles size={13} aria-hidden />
        </button>
      </div>

      {/* Compact Maintenance (Digestion & Dreaming) Popover */}
      {maintPresence.present && (
        <div
          id="uc-maint-panel"
          className="glass-island-strong enter-top-center"
          data-closing={maintPresence.closing || undefined}
          style={{
            position: 'fixed',
            top: 96,
            left: '50%',
            transform: 'translateX(-50%)',
            width: 348,
            maxHeight: 'calc(100vh - 116px)',
            overflow: 'hidden',
            padding: 14,
            zIndex: 'var(--z-panel)',
            pointerEvents: 'auto',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12.5, fontWeight: 600, flexShrink: 0 }}>
            <span>记忆维护任务（提炼 / 消化 / 做梦）</span>
            <button type="button" className="icon-btn" aria-label="关闭维护面板" style={{ width: 22, height: 22 }} onClick={() => setMaintOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('digest');
                onNotify(r.ok ? '已创建竞争档消化任务' : `创建失败：${r.error || '记忆库离线'}`);
                // 不论成败都重拉一次：失败时也要让面板显示的是后端真实状态。
                await reloadMaintTasks();
              }}
            >
              触发消化
            </button>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('dream');
                onNotify(r.ok ? '已创建静态层做梦任务' : `创建失败：${r.error || '记忆库离线'}`);
                await reloadMaintTasks();
              }}
            >
              触发做梦
            </button>
          </div>
          <div className="hairline" />

          {/* Configurable Sink Threshold & Digest Trigger Count */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12 }}>
              <span style={{ color: 'var(--text-secondary)' }}>沉降红线阈值</span>
              <span className="mono" style={{ color: 'var(--accent-red)', fontWeight: 600 }}>{sinkDraft}%</span>
            </div>
            <input
              type="range"
              min={5}
              max={80}
              step={1}
              value={sinkDraft}
              aria-label="沉降红线阈值"
              aria-valuetext={`${sinkDraft}%`}
              onChange={(e) => setSinkDraft(Number(e.target.value))}
              style={{ width: '100%', accentColor: '#f87171', cursor: 'pointer' }}
            />
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12, gap: 10 }}>
              <span style={{ color: 'var(--text-secondary)' }}>触发提炼整理条数</span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                {/* ⚠️ 2026-12-09 修：改成存文本草稿，保存时才解析校验。
                    原先 onChange 里 `Number(v) || 100` 会在清空输入框的瞬间把它顶回 100，
                    用户根本没法删掉重打（删一个字符就弹回 100）。 */}
                <input
                  type="number"
                  min={10}
                  max={500}
                  value={needText}
                  aria-label="触发提炼整理条数"
                  aria-invalid={needInvalid}
                  aria-describedby="uc-need-hint"
                  onChange={(e) => setNeedText(e.target.value)}
                  className="mono"
                  style={{
                    width: 66,
                    padding: '4px 8px',
                    borderRadius: 8,
                    background: 'var(--surface-input)',
                    border: `1px solid ${needInvalid ? 'var(--accent-red)' : 'var(--border-glass)'}`,
                    color: 'var(--text-primary)',
                    fontSize: 12,
                    textAlign: 'right',
                  }}
                />
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>条</span>
              </div>
            </div>
            {needInvalid && (
              <span id="uc-need-hint" style={{ fontSize: 10.5, color: 'var(--accent-red)' }}>
                请输入 10–500 之间的整数
              </span>
            )}
            <button
              className="primary-btn"
              style={{ marginTop: 2, padding: '6px 12px', fontSize: 12, width: '100%' }}
              disabled={needInvalid || savingCfg}
              onClick={async () => {
                if (needInvalid || savingCfg) return;
                setSavingCfg(true);
                const res = await saveMemoryLifecycleConfig(sinkDraft, needParsed);
                setSavingCfg(false);
                // ⚠️ 2026-12-09 修：保存成功后把后端实际落的值写回草稿，
                // 否则后端 clamp 后的值跟界面显示的会不一致（存的是 8、后端夹成 10）。
                setSinkDraft(res.sinkPct);
                setNeedText(String(res.refineNoteCount));
                onUpdateRuntimeMetrics({
                  ...runtimeMetrics,
                  sinkPct: res.sinkPct,
                  refineNoteCount: res.refineNoteCount,
                });
                onNotify(
                  res.persistedToBackend
                    ? `已保存：沉降红线 ${res.sinkPct}% · 触发整理 ${res.refineNoteCount} 条`
                    : `⚠️ 仅本地生效：红线 ${res.sinkPct}% · 触发 ${res.refineNoteCount} 条（后端未持久化，重启后会丢）`,
                );
              }}
            >
              {savingCfg ? '保存中…' : '保存沉降与整理配置'}
            </button>
          </div>
          <div className="hairline" />
          {/* 统一召回配置（只读摘要） */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <button
              type="button"
              aria-expanded={recallCfgOpen}
              onClick={() => setRecallCfgOpen((v) => !v)}
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                width: '100%',
                padding: '2px 0',
                fontSize: 12,
                color: 'var(--text-secondary)',
                background: 'transparent',
                cursor: 'pointer',
              }}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <span>统一召回</span>
                <span
                  className="mono"
                  style={{
                    fontSize: 11,
                    color:
                      recallStatus && (recallStatus.activeSessions > 0 || recallStatus.config.enabled)
                        ? 'var(--accent-green)'
                        : 'var(--text-muted)',
                  }}
                >
                  {recallStatus
                    ? recallStatus.activeSessions > 0
                      ? `运行中 · ${recallStatus.activeSessions} 会话`
                      : recallStatus.config.enabled
                        ? '全局已开'
                        : '按成员控制'
                    : '离线'}
                </span>
              </span>
              <ChevronDown
                size={12}
                style={{
                  transform: recallCfgOpen ? 'rotate(180deg)' : 'rotate(0deg)',
                  transition: 'transform 0.24s var(--spring)',
                }}
              />
            </button>
            <div className="accordion-grid" data-open={recallCfgOpen}>
              <div className="accordion-inner">
                <div
                  style={{
                    padding: '8px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                    display: 'grid',
                    gridTemplateColumns: '1fr auto',
                    gap: '4px 10px',
                    fontSize: 11,
                  }}
                >
                  {recallStatus ? (
                    <>
                      <span style={{ color: 'var(--text-muted)' }}>活跃会话</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.activeSessions}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>长粘贴跳过</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.maxPasteChars} 字
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>会话状态 TTL</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {Math.round(recallStatus.config.sessionStateTtlSec / 60)} 分钟
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>专词稀缺比例</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.ultraRareDfRatio}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>工作 / 情景配额</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.workQuota} / {recallStatus.config.episodicQuota}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>情景硬阈值</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.tauEpisodic}
                      </span>
                    </>
                  ) : (
                    <span style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>离线</span>
                  )}
                </div>
              </div>
            </div>
          </div>
          <div className="hairline" />
          {/* 真实维护任务：数据源 GET /tasks（后端 tasks::list_tasks）。加载/空/错误三态都要说清楚。 */}
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 11.5, flexShrink: 0 }}>
            <span style={{ color: 'var(--text-secondary)' }}>维护任务</span>
            <button
              className="ghost-btn"
              style={{ padding: '1px 8px', fontSize: 10.5 }}
              onClick={() => void reloadMaintTasks()}
              disabled={maintLoading}
            >
              {maintLoading ? '刷新中…' : '刷新'}
            </button>
          </div>
          <div
            style={{
              flex: 1,
              minHeight: 0,
              overflowY: 'auto',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
              paddingRight: 2,
            }}
          >
            {maintLoading && maintTasks.length === 0 && (
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 2px' }}>正在读取维护任务…</div>
            )}
            {!maintLoading && maintError && (
              <div style={{ fontSize: 11.5, color: 'var(--accent-red)', padding: '6px 2px', lineHeight: 1.5 }}>
                维护任务读取失败：{maintError}
                {maintTasks.length > 0 && <div style={{ color: 'var(--text-muted)' }}>下面是上次成功读到的记录。</div>}
              </div>
            )}
            {!maintError && !maintLoading && maintTasks.length === 0 && (
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 2px', lineHeight: 1.5 }}>
                暂无维护任务。点上面的「触发消化」或「触发做梦」后，这里会显示后端真实排队的任务。
              </div>
            )}
            {maintTasks.map((t) => (
              <div
                key={t.id}
                style={{
                  padding: '8px 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-subtle)',
                  border: '1px solid var(--hairline)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 4,
                  flexShrink: 0,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}>
                  <span>{MAINT_KIND_LABELS[t.kind] ?? t.kind}</span>
                  <span
                    className="mono"
                    style={{ fontSize: 11, color: 'var(--text-muted)', display: 'inline-flex', alignItems: 'center', gap: 4 }}
                  >
                    <Clock size={10} />
                    {formatMaintTime(t.createdAt)}
                  </span>
                </div>
                <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  {MAINT_STATE_LABELS[t.state] ?? t.state}
                  {t.total > 0 ? ` · ${t.total} 条候选` : ''}
                  {t.error ? ` · ${t.error}` : ''}
                </div>
                <div className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>{t.id}</div>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Sub-View 1: 60fps Physics Force-Directed Obsidian Starfield Graph */}
      {subView === 'graph' && (
        <VectorGraphView
          nodes={graphNodes}
          edges={graphEdges}
          onOpenNode={async (node) => {
            setActiveReaderNode(node);
            const detail = await fetchMemoryItemDetail(node.id);
            if (detail) {
              setActiveReaderNode((prev) =>
                prev && prev.id === node.id
                  ? {
                      ...prev,
                      markdown: detail.markdown ?? prev.markdown,
                      attachments: detail.attachments ?? prev.attachments,
                    }
                  : prev,
              );
            }
          }}
        />
      )}

      {/* Sub-View 2: Competition Pool — 760px Single-Column Stream with Multi-Select Tags & <30% Red Alert */}
      {subView === 'pool' && (
        <main
          className="enter-swap"
          style={{
            position: 'fixed',
            top: 104,
            bottom: 16,
            left: navCollapsed ? 96 : 244,
            right: permOpen ? 320 : 24,
            display: 'flex',
            justifyContent: 'center',
            pointerEvents: 'none',
            transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
          }}
        >
          <div
            style={{
              width: 'min(760px, 100%)',
              height: '100%',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              pointerEvents: 'auto',
            }}
          >
            {/* Floating Filter & Sort Control Bar */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '10px 14px',
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                {POOL_KINDS.map((k) => {
                  const active = selectedKinds.includes(k);
                  return (
                    <button
                      key={k}
                      className="composer-chip"
                      onClick={() => toggleKind(k)}
                      style={{
                        padding: '4px 10px',
                        borderRadius: 'var(--radius-pill)',
                        fontSize: 12,
                        background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                        border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                        color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                      }}
                    >
                      {POOL_KIND_LABELS[k]}
                    </button>
                  );
                })}
              </div>

              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                    padding: '4px 10px',
                    borderRadius: 'var(--radius-pill)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <Search size={12} color="var(--text-muted)" />
                  <input
                    value={poolSearch}
                    onChange={(e) => setPoolSearch(e.target.value)}
                    placeholder="筛选…"
                    style={{ width: 92, background: 'transparent', border: 'none', fontSize: 12 }}
                  />
                  {poolSearch && (
                    <button
                      type="button"
                      className="icon-btn"
                      aria-label="清空筛选"
                      onClick={() => setPoolSearch('')}
                      style={{ width: 18, height: 18, padding: 0 }}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>

                <button
                  className="composer-chip mono"
                  onClick={() => {
                    setSortBy('heat');
                    window.setTimeout(() => {
                      redlineRef.current?.scrollIntoView({ behavior: 'smooth', block: 'start' });
                    }, 40);
                  }}
                  title={`点击定位到热度 < ${sinkPct}% 红线警示区`}
                  style={{
                    padding: '4px 9px',
                    borderRadius: 'var(--radius-pill)',
                    fontSize: 11.5,
                    background: lowHeatPool.length > 0 ? 'var(--accent-red-bg)' : 'var(--surface-subtle)',
                    border: lowHeatPool.length > 0 ? '1px solid var(--accent-red-border)' : '1px solid var(--border-glass)',
                    color: lowHeatPool.length > 0 ? 'var(--text-danger-soft)' : 'var(--text-muted)',
                  }}
                >
                  &lt;{sinkPct}% · {lowHeatPool.length} 条
                </button>

                <div className="segmented">
                  <button
                    className={`segmented-btn composer-chip ${sortBy === 'time' ? 'active' : ''}`}
                    onClick={() => setSortBy('time')}
                  >
                    按时间
                  </button>
                  <button
                    className={`segmented-btn composer-chip ${sortBy === 'heat' ? 'active' : ''}`}
                    onClick={() => setSortBy('heat')}
                  >
                    按热度
                  </button>
                </div>
              </div>
            </div>

            {/* Single-Column Pool Stream */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
                paddingRight: 4,
                animationDelay: '0.05s',
              }}
            >
              {filteredPool.length === 0 && (
                <div
                  className="glass-island fade-in"
                  style={{
                    padding: 28,
                    textAlign: 'center',
                    color: 'var(--text-muted)',
                    fontSize: 13,
                    display: 'flex',
                    flexDirection: 'column',
                    alignItems: 'center',
                    gap: 10,
                  }}
                >
                  <span>当前筛选条件下暂无竞争档记忆</span>
                  {(selectedKinds.length > 0 || poolSearch.trim()) && (
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ fontSize: 12, padding: '4px 12px' }}
                      onClick={() => {
                        setSelectedKinds([]);
                        setPoolSearch('');
                      }}
                    >
                      重置筛选
                    </button>
                  )}
                </div>
              )}
              {(sortBy === 'heat' ? highHeatPool : filteredPool).map((item) => {
                const expanded = expandedPoolId === item.id;
                return (
                  <article
                    key={item.id}
                    className="glass-island pool-card"
                    // ⚠️ 2026-12-09 修：原先是裸 article onClick —— 键盘完全无法展开/收起长文本。
                    role="button"
                    tabIndex={0}
                    aria-expanded={expanded}
                    onClick={() => {
                      // 拖选文字时不触发展开（APG disclosure-card 的做法）
                      if ((window.getSelection()?.toString() ?? '').length > 0) return;
                      setExpandedPoolId(expanded ? null : item.id);
                    }}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        setExpandedPoolId(expanded ? null : item.id);
                      }
                    }}
                    style={{
                      padding: '13px 16px',
                      borderRadius: 'var(--radius-card)',
                      cursor: 'pointer',
                    }}
                  >
                    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8 }}>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12, color: 'var(--text-secondary)' }}>
                        <span style={{ color: 'var(--text-primary)', fontWeight: 500 }}>{item.authorName}</span>
                        <span>·</span>
                        <span>{item.time}</span>
                        <span
                          style={{
                            padding: '1px 7px',
                            borderRadius: 'var(--radius-pill)',
                            background: 'var(--surface-chip)',
                            fontSize: 11,
                          }}
                        >
                          {POOL_KIND_LABELS[item.kind]}
                        </span>
                      </div>
                      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                        <div style={{ width: 44, height: 3, borderRadius: 2, background: 'var(--surface-track)', overflow: 'hidden' }}>
                          <div style={{ width: `${item.heat}%`, height: '100%', background: 'var(--accent-blue)', transition: 'width 0.35s var(--spring)' }} />
                        </div>
                        <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          {item.heat}%
                        </span>
                      </div>
                    </div>
                    <div
                      className="bubble-selectable"
                      style={{
                        fontSize: 13.5,
                        lineHeight: 1.65,
                        color: 'var(--text-primary)',
                        display: expanded ? 'block' : '-webkit-box',
                        WebkitLineClamp: expanded ? undefined : 3,
                        WebkitBoxOrient: 'vertical',
                        overflow: 'hidden',
                      }}
                    >
                      {item.text}
                    </div>
                  </article>
                );
              })}

              {/* Heat < 30% Divider & Restrained Crimson Warning Cards (when sorted by heat) */}
              {sortBy === 'heat' && lowHeatPool.length > 0 && (
                <>
                  <div ref={redlineRef} style={{ display: 'flex', alignItems: 'center', gap: 12, padding: '6px 4px' }}>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                    <span className="mono" style={{ fontSize: 11, color: 'var(--accent-red)' }}>
                      热度 &lt; {sinkPct}% · {lowHeatPool.length} 条
                    </span>
                    <div style={{ flex: 1, height: 1, background: 'rgba(248, 113, 113, 0.34)' }} />
                  </div>

                  {lowHeatPool.map((item) => {
                    const expanded = expandedPoolId === item.id;
                    return (
                      <article
                        key={item.id}
                        className="pool-card low-heat"
                        // ⚠️ 2026-12-09 修：补键盘可达（同上）
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        onClick={() => {
                          if ((window.getSelection()?.toString() ?? '').length > 0) return;
                          setExpandedPoolId(expanded ? null : item.id);
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setExpandedPoolId(expanded ? null : item.id);
                          }
                        }}
                        style={{
                          padding: '13px 16px',
                          borderRadius: 'var(--radius-card)',
                          cursor: 'pointer',
                          background: 'var(--accent-red-bg)',
                          backdropFilter: 'var(--blur-glass)',
                          border: '1px solid var(--accent-red-border)',
                          borderLeft: '2.5px solid var(--accent-red)',
                          boxShadow: 'var(--shadow-bubble)',
                        }}
                      >
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', marginBottom: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12, color: 'var(--text-danger-meta)' }}>
                            <span style={{ color: 'var(--text-danger-strong)', fontWeight: 500 }}>{item.authorName}</span>
                            <span>·</span>
                            <span>{item.time}</span>
                            <span
                              style={{
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
                                background: 'var(--accent-red-bg)',
                                color: 'var(--text-danger-soft)',
                                fontSize: 11,
                              }}
                            >
                              {POOL_KIND_LABELS[item.kind]}
                            </span>
                          </div>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                            <div style={{ width: 44, height: 3, borderRadius: 2, background: 'rgba(248,113,113,0.18)', overflow: 'hidden' }}>
                              <div style={{ width: `${item.heat}%`, height: '100%', background: 'var(--accent-red)' }} />
                            </div>
                            <span className="mono" style={{ fontSize: 11.5, color: 'var(--accent-red)', fontWeight: 600 }}>
                              {item.heat}%
                            </span>
                          </div>
                        </div>
                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13.5,
                            lineHeight: 1.65,
                            color: 'var(--text-danger-body)',
                            display: expanded ? 'block' : '-webkit-box',
                            WebkitLineClamp: expanded ? undefined : 3,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                          }}
                        >
                          {item.text}
                        </div>
                      </article>
                    );
                  })}
                </>
              )}
            </div>
          </div>
        </main>
      )}

      {/* Sub-View 3: Handover Archive — Filter by Agent Member Cards + Workspace, Sorted by Time Desc */}
      {subView === 'handover' && (
        <main
          className="enter-swap"
          style={{
            position: 'fixed',
            top: 104,
            bottom: 16,
            left: navCollapsed ? 96 : 244,
            right: permOpen ? 320 : 24,
            display: 'flex',
            justifyContent: 'center',
            pointerEvents: 'none',
            transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
          }}
        >
          <div
            style={{
              width: 'min(760px, 100%)',
              height: '100%',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              pointerEvents: 'auto',
            }}
          >
            {/* Agent Member Cards + Workspace Filter Island */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '12px 14px',
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
              }}
            >
              {/* Row 1: Agent Member Cards */}
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                {(
                  [
                    { id: 'all' as const, name: '全部成员', short: '全', avatarUrl: undefined },
                    ...members.map((m) => ({
                      id: m.id as HandoverItem['authorId'],
                      name: m.name,
                      short: m.short,
                      avatarUrl: m.avatarUrl,
                    })),
                    { id: 'other' as const, name: '未署名', short: '?', avatarUrl: undefined },
                  ]
                ).map((card) => {
                  const count = handoverAgentCounts[card.id] ?? 0;
                  if (card.id === 'other' && count === 0) return null;
                  const active = handoverAgent === card.id;
                  return (
                    <button
                      key={card.id}
                      className="composer-chip"
                      onClick={() => {
                        setHandoverAgent(card.id);
                        setHandoverWs('all');
                      }}
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 8,
                        padding: '6px 11px 6px 7px',
                        borderRadius: 'var(--radius-control)',
                        background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                        border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                        color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                      }}
                    >
                      <span
                        style={{
                          width: 22,
                          height: 22,
                          borderRadius: '50%',
                          overflow: 'hidden',
                          background: 'var(--surface-avatar)',
                          border: '1px solid var(--border-glass)',
                          display: 'grid',
                          placeItems: 'center',
                          fontSize: 11,
                          color: 'var(--text-primary)',
                        }}
                      >
                        {card.avatarUrl ? (
                          <img src={card.avatarUrl} alt={card.name} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                        ) : (
                          card.short
                        )}
                      </span>
                      <span style={{ fontSize: 12.5, fontWeight: active ? 500 : 400 }}>{card.name}</span>
                      <span className="mono" style={{ fontSize: 11, color: active ? 'var(--accent-blue)' : 'var(--text-muted)' }}>
                        {count}
                      </span>
                    </button>
                  );
                })}
              </div>

              <div className="hairline" />

              {/* Row 2: Workspace Filter Pills + Search */}
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  <button
                    className="composer-chip"
                    onClick={() => setHandoverWs('all')}
                    style={{
                      padding: '3px 10px',
                      borderRadius: 'var(--radius-pill)',
                      fontSize: 11.5,
                      background: handoverWs === 'all' ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                      border: handoverWs === 'all' ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                      color: handoverWs === 'all' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                  >
                    全部工作区
                  </button>
                  {handoverWorkspaces.map(([ws, count]) => {
                    const active = handoverWs === ws;
                    return (
                      <button
                        key={ws}
                        className="composer-chip"
                        onClick={() => setHandoverWs(active ? 'all' : ws)}
                        style={{
                          padding: '3px 10px',
                          borderRadius: 'var(--radius-pill)',
                          fontSize: 11.5,
                          background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                          border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                          color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                        }}
                      >
                        {ws} ({count})
                      </button>
                    );
                  })}
                </div>

                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                    padding: '4px 10px',
                    borderRadius: 'var(--radius-pill)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                  }}
                >
                  <Search size={12} color="var(--text-muted)" />
                  <input
                    value={handoverSearch}
                    onChange={(e) => setHandoverSearch(e.target.value)}
                    placeholder="搜索交接…"
                    style={{ width: 108, background: 'transparent', border: 'none', fontSize: 12 }}
                  />
                  {handoverSearch && (
                    <button
                      type="button"
                      className="icon-btn"
                      aria-label="清空搜索"
                      onClick={() => setHandoverSearch('')}
                      style={{ width: 18, height: 18, padding: 0 }}
                    >
                      <X size={11} />
                    </button>
                  )}
                </div>
              </div>
            </div>

            {/* Chronological Handover Stream (Newest First) */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                display: 'flex',
                flexDirection: 'column',
                gap: 10,
                paddingRight: 4,
              }}
            >
              {filteredHandovers.length === 0 ? (
                <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                  当前筛选条件下暂无交接记录
                </div>
              ) : (
                filteredHandovers.map((h) => {
                  const memberMatch = members.find((m) => m.id === h.authorId);
                  return (
                    <article
                      key={h.id}
                      className="glass-island glass-card-hover"
                      // ⚠️ 2026-12-09 修：原先是裸 article onClick —— 交接条目全靠鼠标点开，
                      // 键盘用户一条都读不了。补 role/tabIndex/Enter+Space。
                      role="button"
                      tabIndex={0}
                      onClick={() => {
                        if ((window.getSelection()?.toString() ?? '').length > 0) return;
                        void openHandoverReader(h);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          void openHandoverReader(h);
                        }
                      }}
                      style={{
                        padding: '14px 18px',
                        borderRadius: 'var(--radius-card)',
                        cursor: 'pointer',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                        <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                          <span
                            style={{
                              width: 22,
                              height: 22,
                              borderRadius: '50%',
                              overflow: 'hidden',
                              flexShrink: 0,
                              background: 'var(--surface-avatar)',
                              border: '1px solid var(--border-glass)',
                              display: 'grid',
                              placeItems: 'center',
                              fontSize: 10.5,
                              color: 'var(--text-primary)',
                            }}
                          >
                            {memberMatch?.avatarUrl ? (
                              <img src={memberMatch.avatarUrl} alt={h.authorName} style={{ width: '100%', height: '100%', objectFit: 'cover' }} />
                            ) : (
                              memberMatch?.short ?? h.authorName.slice(0, 1)
                            )}
                          </span>
                          <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                            {memberMatch?.name ?? h.authorName}
                          </span>
                          <span
                            style={{
                              padding: '1px 8px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'rgba(159,202,255,0.1)',
                              border: '1px solid rgba(159,202,255,0.2)',
                              color: 'var(--accent-blue)',
                              fontSize: 11,
                              whiteSpace: 'nowrap',
                              flexShrink: 0,
                            }}
                          >
                            {h.workspace}
                          </span>
                        </div>
                        <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', flexShrink: 0 }}>
                          {h.date} · #{h.id}
                        </div>
                      </div>

                      <div style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)', lineHeight: 1.45 }}>
                        {h.title}
                      </div>

                      {h.summary && (
                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13,
                            lineHeight: 1.6,
                            color: 'var(--text-secondary)',
                            display: '-webkit-box',
                            WebkitLineClamp: 2,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                          }}
                        >
                          {h.summary}
                        </div>
                      )}
                    </article>
                  );
                })
              )}
            </div>
          </div>
        </main>
      )}

      {/* Sub-View 4: Episodic Memory & Event Anchors — 760px Single-Column Stream */}
      {subView === 'episodic' && (
        <main
          className="enter-swap"
          style={{
            position: 'fixed',
            top: 104,
            bottom: 16,
            left: navCollapsed ? 96 : 244,
            right: permOpen ? 320 : 24,
            display: 'flex',
            justifyContent: 'center',
            pointerEvents: 'none',
            transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
          }}
        >
          <div
            style={{
              width: 'min(760px, 100%)',
              height: '100%',
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
              pointerEvents: 'auto',
            }}
          >
            {/* Compact Filter Bar */}
            <div
              className="glass-island enter-top"
              style={{
                padding: '10px 14px',
                borderRadius: 'var(--radius-card)',
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
              }}
            >
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                <div className="segmented" style={{ position: 'relative' }}>
                  <div
                    aria-hidden
                    style={{
                      position: 'absolute',
                      top: 3,
                      bottom: 3,
                      left: episodicMode === 'events' ? 3 : 'calc(50% + 1px)',
                      width: 'calc(50% - 4px)',
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-chip-active)',
                      boxShadow: 'inset 0 1px 0 var(--specular-top)',
                      transition: 'left 0.24s var(--spring)',
                      pointerEvents: 'none',
                    }}
                  />
                  <button
                    type="button"
                    className="segmented-btn composer-chip"
                    style={{
                      minWidth: 74,
                      position: 'relative',
                      zIndex: 'var(--z-content)',
                      background: 'transparent',
                      color: episodicMode === 'events' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                    onClick={() => setEpisodicMode('events')}
                  >
                    事件锚点
                  </button>
                  <button
                    type="button"
                    className="segmented-btn composer-chip"
                    style={{
                      minWidth: 74,
                      position: 'relative',
                      zIndex: 'var(--z-content)',
                      background: 'transparent',
                      color: episodicMode === 'items' ? 'var(--text-primary)' : 'var(--text-secondary)',
                    }}
                    onClick={() => setEpisodicMode('items')}
                  >
                    情景条目
                  </button>
                </div>

                <div key={episodicMode} className="enter-swap" style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                  {episodicMode === 'events'
                    ? (
                        [
                          { id: 'all', label: '全部' },
                          { id: 'active', label: '活跃' },
                          { id: 'dormant', label: '休眠' },
                        ] as const
                      ).map((chip) => {
                        const active = eventStatusFilter === chip.id;
                        return (
                          <button
                            key={chip.id}
                            type="button"
                            className="composer-chip"
                            onClick={() => setEventStatusFilter(chip.id)}
                            style={{
                              padding: '4px 10px',
                              borderRadius: 'var(--radius-pill)',
                              fontSize: 12,
                              background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                              border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                              color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                            }}
                          >
                            {chip.label}
                          </button>
                        );
                      })
                    : (
                        <>
                          {(
                            [
                              { id: 'all', label: '全部成员' },
                              ...members.map((m) => ({ id: m.id, label: m.name })),
                            ] as Array<{ id: string; label: string }>
                          ).map((chip) => {
                            const active = episodicOwnerFilter === chip.id;
                            return (
                              <button
                                key={`owner-${chip.id}`}
                                type="button"
                                className="composer-chip"
                                onClick={() => setEpisodicOwnerFilter(chip.id)}
                                style={{
                                  padding: '4px 10px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 12,
                                  background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                                  color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                                }}
                              >
                                {chip.label}
                              </button>
                            );
                          })}
                          <span style={{ width: 1, height: 14, background: 'var(--hairline)', margin: '0 2px' }} />
                          {(
                            [
                              { id: 'all', label: '全部' },
                              { id: 'shared_read', label: '共享' },
                              { id: 'private_only', label: '私密' },
                            ] as const
                          ).map((chip) => {
                            const active = episodicVisFilter === chip.id;
                            return (
                              <button
                                key={chip.id}
                                type="button"
                                className="composer-chip"
                                onClick={() => setEpisodicVisFilter(chip.id)}
                                style={{
                                  padding: '4px 10px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 12,
                                  background: active ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: active ? '1px solid var(--border-chip-active)' : '1px solid var(--border-glass)',
                                  color: active ? 'var(--text-primary)' : 'var(--text-secondary)',
                                }}
                              >
                                {chip.label}
                              </button>
                            );
                          })}
                        </>
                      )}
                </div>
              </div>

              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  gap: 6,
                  padding: '4px 10px',
                  borderRadius: 'var(--radius-pill)',
                  background: 'var(--surface-input)',
                  border: '1px solid var(--border-glass)',
                }}
              >
                <Search size={12} color="var(--text-muted)" />
                <input
                  className="office-composer-input"
                  value={episodicSearch}
                  onChange={(e) => setEpisodicSearch(e.target.value)}
                  placeholder="筛选…"
                  style={{ width: 96, background: 'transparent', border: 'none', fontSize: 12 }}
                />
                {episodicSearch && (
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label="清空筛选"
                    onClick={() => setEpisodicSearch('')}
                    style={{ width: 18, height: 18, padding: 0 }}
                  >
                    <X size={11} />
                  </button>
                )}
              </div>
            </div>

            {/* Single-Column Episodic / Event Stream */}
            <div
              className="enter-bottom"
              style={{
                flex: 1,
                overflowY: 'auto',
                paddingRight: 4,
              }}
            >
              <div
                key={episodicMode}
                className="enter-swap"
                style={{
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 10,
                }}
              >
              {episodicMode === 'events' ? (
                filteredEventAnchors.length === 0 ? (
                  <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                    暂无事件锚点
                  </div>
                ) : (
                  filteredEventAnchors.map((ev) => {
                    const expanded = expandedEventId === ev.id;
                    const heat = Math.round(Math.min(100, Math.max(0, ev.heatPct)));
                    return (
                      <article
                        key={ev.id}
                        className="glass-island pool-card"
                        role="button"
                        tabIndex={0}
                        aria-expanded={expanded}
                        onClick={() => {
                          if ((window.getSelection()?.toString() ?? '').length > 0) return;
                          setExpandedEventId(expanded ? null : ev.id);
                        }}
                        onKeyDown={(e) => {
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            setExpandedEventId(expanded ? null : ev.id);
                          }
                        }}
                        style={{
                          padding: '13px 16px',
                          borderRadius: 'var(--radius-card)',
                          cursor: 'pointer',
                        }}
                      >
                        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flexWrap: 'wrap' }}>
                              <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                                {ev.title}
                              </span>
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--surface-chip)',
                                  fontSize: 11,
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {ev.scope === 'shared' ? '共享' : '个人'}
                              </span>
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: ev.status === 'active' ? 'var(--surface-chip-active)' : 'var(--surface-subtle)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 11,
                                  color: ev.status === 'active' ? 'var(--text-primary)' : 'var(--text-muted)',
                                }}
                              >
                                {ev.status === 'active' ? '活跃' : '休眠'}
                              </span>
                            </div>
                            <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexShrink: 0 }}>
                              <div style={{ width: 44, height: 3, borderRadius: 'var(--radius-pill)', background: 'var(--surface-track)', overflow: 'hidden' }}>
                                <div
                                  style={{
                                    width: `${heat}%`,
                                    height: '100%',
                                    background: ev.status === 'active' ? 'var(--accent-blue)' : 'var(--text-muted)',
                                    transition: 'width 0.35s var(--spring)',
                                  }}
                                />
                              </div>
                              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)', fontVariantNumeric: 'tabular-nums' }}>
                                {heat}%
                              </span>
                            </div>
                          </div>

                          {ev.cues.length > 0 && (
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                              {ev.cues.slice(0, 3).map((cue) => (
                                <span
                                  key={cue}
                                  style={{
                                    padding: '1px 8px',
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--surface-subtle)',
                                    border: '1px solid var(--hairline)',
                                    fontSize: 11,
                                    color: 'var(--text-secondary)',
                                  }}
                                >
                                  {cue}
                                </span>
                              ))}
                              {ev.cues.length > 3 && (
                                <span
                                  className="mono"
                                  style={{
                                    fontSize: 11,
                                    color: 'var(--text-muted)',
                                    opacity: expanded ? 0 : 1,
                                    transition: 'opacity 0.2s ease',
                                  }}
                                >
                                  +{ev.cues.length - 3}
                                </span>
                              )}
                            </div>
                          )}
                        </div>

                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                marginTop: 8,
                                paddingTop: 8,
                                borderTop: '1px solid var(--hairline)',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 6,
                              }}
                            >
                              {ev.cues.length > 3 && (
                                <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                                  {ev.cues.slice(3).map((cue) => (
                                    <span
                                      key={cue}
                                      style={{
                                        padding: '1px 8px',
                                        borderRadius: 'var(--radius-pill)',
                                        background: 'var(--surface-subtle)',
                                        border: '1px solid var(--hairline)',
                                        fontSize: 11,
                                        color: 'var(--text-secondary)',
                                      }}
                                    >
                                      {cue}
                                    </span>
                                  ))}
                                </div>
                              )}
                              <div
                                className="mono bubble-selectable"
                                style={{
                                  display: 'flex',
                                  flexWrap: 'wrap',
                                  gap: '4px 12px',
                                  fontSize: 11,
                                  color: 'var(--text-muted)',
                                }}
                              >
                                <span>{ev.id}</span>
                                {ev.workspaceKey && <span>{ev.workspaceKey}</span>}
                                {ev.ownerAgentId && <span>{ev.ownerAgentId}</span>}
                                {ev.parentEventId && <span>parent:{ev.parentEventId}</span>}
                                <span>{formatMaintTime(ev.lastActiveAt)}</span>
                              </div>
                            </div>
                          </div>
                        </div>
                      </article>
                    );
                  })
                )
              ) : filteredEpisodicItems.length === 0 ? (
                <div className="glass-island fade-in" style={{ padding: 28, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
                  暂无情景条目
                </div>
              ) : (
                filteredEpisodicItems.map((it) => {
                  const expanded = expandedEpisodicId === it.id;
                  const memberMatch = members.find((m) => m.id === it.ownerAgentId);
                  return (
                    <article
                      key={it.id}
                      className="glass-island pool-card"
                      role="button"
                      tabIndex={0}
                      aria-expanded={expanded}
                      onClick={() => {
                        if ((window.getSelection()?.toString() ?? '').length > 0) return;
                        setExpandedEpisodicId(expanded ? null : it.id);
                      }}
                      onKeyDown={(e) => {
                        if (e.key === 'Enter' || e.key === ' ') {
                          e.preventDefault();
                          setExpandedEpisodicId(expanded ? null : it.id);
                        }
                      }}
                      style={{
                        padding: '13px 16px',
                        borderRadius: 'var(--radius-card)',
                        cursor: 'pointer',
                      }}
                    >
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0, flexWrap: 'wrap' }}>
                            <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                              {memberMatch?.name ?? it.ownerAgentId}
                            </span>
                            <span
                              style={{
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
                                background: 'var(--surface-chip)',
                                fontSize: 11,
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {it.visibility === 'private_only' ? '私密' : '共享'}
                            </span>
                            {it.emotionSource !== 'none' && (
                              <span
                                style={{
                                  padding: '1px 7px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--surface-subtle)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 11,
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {it.emotionSource === 'recorded' ? '记录情绪' : '推断情绪'}
                              </span>
                            )}
                          </div>
                          <div className="mono" style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 11, color: 'var(--text-muted)', flexShrink: 0 }}>
                            <span>{it.sourceTxRefs.length} 引用</span>
                            <span>{formatMaintTime(it.updatedAt || it.createdAt)}</span>
                          </div>
                        </div>

                        <div style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)', lineHeight: 1.45 }}>
                          {it.title}
                        </div>

                        <div
                          className="bubble-selectable"
                          style={{
                            fontSize: 13,
                            lineHeight: 1.6,
                            color: 'var(--text-secondary)',
                            display: expanded ? 'block' : '-webkit-box',
                            WebkitLineClamp: expanded ? undefined : 2,
                            WebkitBoxOrient: 'vertical',
                            overflow: 'hidden',
                            whiteSpace: expanded ? 'pre-wrap' : undefined,
                          }}
                        >
                          {it.body}
                        </div>
                      </div>

                      {it.cues.length > 0 && (
                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap', marginTop: 8, paddingTop: 6, borderTop: '1px solid var(--hairline)' }}>
                              {it.cues.map((cue) => (
                                <span
                                  key={cue}
                                  style={{
                                    padding: '1px 8px',
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--surface-subtle)',
                                    border: '1px solid var(--hairline)',
                                    fontSize: 11,
                                    color: 'var(--text-secondary)',
                                  }}
                                >
                                  {cue}
                                </span>
                              ))}
                            </div>
                          </div>
                        </div>
                      )}
                    </article>
                  );
                })
              )}
              </div>
            </div>
          </div>
        </main>
      )}

      {subView === 'database' && (
        <DatabaseManagerPanel
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          onNotify={onNotify}
        />
      )}

      {/* Right Collapsible Permanent-Layer Island with Smooth Accordion Drawers */}
      {!permOpen ? (
        <button
          className="glass-island enter-right composer-chip"
          onClick={() => setPermOpen(true)}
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
          <span style={{ fontSize: 12.5 }}>永久层</span>
        </button>
      ) : (
        <aside
          className="glass-island enter-right"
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
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <span style={{ fontWeight: 600, fontSize: 13 }}>永久层</span>
            <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
              <button
                className="composer-chip"
                onClick={() => setPermSharedMode((v) => !v)}
                style={{
                  padding: '3px 10px',
                  borderRadius: 'var(--radius-pill)',
                  fontSize: 11.5,
                  background: permSharedMode ? 'var(--btn-solid-bg)' : 'var(--surface-chip)',
                  color: permSharedMode ? 'var(--btn-solid-fg)' : 'var(--text-primary)',
                  fontWeight: permSharedMode ? 600 : 400,
                  border: '1px solid var(--border-glass)',
                }}
              >
                共有
              </button>
              <button className="icon-btn" title="收起永久层" onClick={() => setPermOpen(false)}>
                <PanelRightClose size={14} />
              </button>
            </div>
          </div>

          <div className="accordion-grid" data-open={!permSharedMode}>
            <div className="accordion-inner">
              <SidebarMemberList
                members={members}
                selectedId={selectedMemberId}
                onSelect={setSelectedMemberId}
              />
            </div>
          </div>

          {/* Selected member's second-level controls, separate from the shared memo view. */}
          <div className="accordion-grid" data-open={!permSharedMode && canToggleRecall}>
            <div className="accordion-inner">
              {selectedMemberId && canToggleRecall && (
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    padding: '7px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                    fontSize: 12,
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                    <span id="uc-member-passive-recall" style={{ color: 'var(--text-primary)' }}>被动召回</span>
                    {recallHostSettings !== null && recallHostSettings[selectedMemberId] === undefined && (
                      <span style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>跟随宿主</span>
                    )}
                  </div>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <button
                      type="button"
                      className="composer-chip"
                      style={{
                        padding: '2px 8px',
                        borderRadius: 'var(--radius-pill)',
                        fontSize: 11,
                        background: 'var(--surface-chip)',
                        border: '1px solid var(--hairline)',
                        color: 'var(--text-secondary)',
                      }}
                      title="跳转到情景页查看该成员的私有情景"
                      onClick={() => {
                        setSubView('episodic');
                        setEpisodicMode('items');
                        setEpisodicOwnerFilter(selectedMemberId);
                      }}
                    >
                      看情景
                    </button>
                    <button
                      type="button"
                      className="toggle-switch"
                      role="switch"
                      aria-labelledby="uc-member-passive-recall"
                      aria-checked={recallHostSettings?.[selectedMemberId] === true}
                      data-checked={recallHostSettings?.[selectedMemberId] === true}
                      disabled={recallSwitchPending}
                      title={recallHostSettings === null
                        ? '点击可立即重试并切换被动召回'
                        : recallHostSettings[selectedMemberId] === undefined
                          ? '尚未在控制台覆盖（当前跟随宿主本地配置）；点击即可由控制台接管'
                          : '下一轮对话生效'}
                      onClick={() => void toggleMemberRecall()}
                    />
                  </div>
                </div>
              )}
            </div>
          </div>

          <div className="accordion-grid" data-open={visiblePermanentMemos.length > 0}>
            <div className="accordion-inner">
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {!permSharedMode && <div className="hairline" style={{ marginBottom: 2 }} />}
                {visiblePermanentMemos.map((memo) => {
                  const histOpen = historyMemoId === memo.uid;
                  const isLocked = Boolean(memo.locked);
                  return (
                    <div
                      key={memo.uid}
                      className="enter-pop"
                      style={{
                        padding: '9px 10px',
                        borderRadius: 'var(--radius-control)',
                        background: isLocked ? 'var(--locked-bg)' : 'var(--surface-subtle)',
                        border: isLocked ? '1px solid var(--locked-border)' : '1px solid var(--hairline)',
                      }}
                    >
                      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 6, marginBottom: 4 }}>
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5, fontSize: 11.5, color: 'var(--accent-blue)', fontWeight: isLocked ? 600 : 500 }}>
                          {isLocked && <Lock size={11} />}
                          {memo.topic}
                        </span>
                        {isLocked ? (
                          <span
                            className="mono"
                            title={memo.source ? `Git 正本：${memo.source}（只读锁定，不计入注入预算）` : '系统内置只读'}
                            style={{
                              fontSize: 10,
                              padding: '1px 6px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'rgba(91,157,249,0.12)',
                              color: 'var(--accent-blue)',
                              whiteSpace: 'nowrap',
                            }}
                          >
                            {memo.countsAgainstBudget === false ? '只读 · 不占预算' : '只读锁定'}
                          </span>
                        ) : (
                          <button
                            className={`icon-btn ${histOpen ? 'active' : ''}`}
                            style={{ width: 20, height: 20 }}
                            title="查看历史版本并恢复"
                            onClick={() => setHistoryMemoId((cur) => (cur === memo.uid ? null : memo.uid))}
                          >
                            <History size={11} />
                          </button>
                        )}
                      </div>
                      <div
                        className="bubble-selectable"
                        style={{
                          fontSize: 12,
                          lineHeight: 1.55,
                          color: 'var(--text-primary)',
                          whiteSpace: isLocked ? 'pre-wrap' : undefined,
                          maxHeight: isLocked && !histOpen ? 120 : undefined,
                          overflow: isLocked && !histOpen ? 'hidden' : undefined,
                        }}
                      >
                        {memoOverrides[memo.uid]?.content ?? memo.content}
                      </div>
                      {isLocked && (
                        <div style={{ marginTop: 6, display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, fontSize: 10.5, color: 'var(--text-muted)' }}>
                          <span className="mono" style={{ minWidth: 0, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={memo.source || 'prompts/opening.md'}>
                            {memo.source || 'prompts/opening.md'}
                          </span>
                          <button
                            className="ghost-btn"
                            style={{ padding: '1px 7px', fontSize: 10.5, flexShrink: 0 }}
                            onClick={() => setHistoryMemoId((cur) => (cur === memo.uid ? null : memo.uid))}
                          >
                            {histOpen ? '收起' : '展开全文'}
                          </button>
                        </div>
                      )}
                      {!isLocked && (
                        <div className="accordion-grid" data-open={histOpen}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                marginTop: 8,
                                paddingTop: 7,
                                borderTop: '1px solid var(--hairline)',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 5,
                              }}
                            >
                              {histLoading && (
                                <div style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>正在读取历史版本…</div>
                              )}
                              {!histLoading && histError && (
                                <div style={{ fontSize: 10.5, color: 'var(--accent-red)', lineHeight: 1.5 }}>
                                  历史版本读取失败：{histError}
                                </div>
                              )}
                              {!histLoading && !histError && histVersions && histVersions.length === 0 && (
                                <div style={{ fontSize: 10.5, color: 'var(--text-muted)', lineHeight: 1.5 }}>
                                  暂无历史版本（当前 v{histCurrentVersion ?? 1}）。改过一次之后才会出现旧归档。
                                </div>
                              )}
                              {!histLoading &&
                                !histError &&
                                histVersions?.map((ver) => (
                                  <div
                                    key={ver.version}
                                    style={{
                                      display: 'flex',
                                      alignItems: 'center',
                                      justifyContent: 'space-between',
                                      fontSize: 11,
                                      color: 'var(--text-secondary)',
                                      gap: 8,
                                    }}
                                  >
                                    <span className="mono" style={{ minWidth: 0, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                      v{ver.version}
                                      {ver.reason ? ` · ${ver.reason}` : ''}
                                      {ver.archivedAt ? ` · ${formatMaintTime(ver.archivedAt)}` : ''}
                                    </span>
                                    <button
                                      className="ghost-btn"
                                      style={{ padding: '2px 8px', fontSize: 11, flexShrink: 0 }}
                                      onClick={() => setPendingRestore({ memo, version: ver })}
                                    >
                                      恢复
                                    </button>
                                  </div>
                                ))}
                            </div>
                          </div>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          </div>
        </aside>
      )}

      {/* Centered Large Frosted Markdown Reader Modal (Double-Click Graph Node) */}
      {readerPresence.present && readerPresence.value && (
        <div
          className="backdrop-in"
          data-closing={readerPresence.closing || undefined}
          // ⚠️ 2026-12-09 修：补对话框语义 + 遮罩点击只判遮罩本身
          role="dialog"
          aria-modal="true"
          aria-label="记忆正文阅读"
          onClick={(e) => {
            if (e.target === e.currentTarget) setActiveReaderNode(null);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(700px, 92vw)',
              maxHeight: '82vh',
              display: 'flex',
              flexDirection: 'column',
              overflow: 'hidden',
            }}
          >
            <div style={{ padding: '18px 22px 14px', display: 'flex', alignItems: 'flex-start', justifyContent: 'space-between', gap: 16 }}>
              <div>
                <h2 style={{ margin: 0, fontSize: 18, fontWeight: 600 }}>{readerPresence.value.title}</h2>
                <div className="mono" style={{ marginTop: 6, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  {/* ⚠️ 2026-12-09 修：图谱节点后端不返回 date / heat（实测节点键只有
                      id/title/category/status/tier/x/y），原先这里显示的「热度 50%」是
                      client.ts 里硬编码的常数 —— 属于显示假数据，直接不显示。
                      date 同理为空，只有确实有值才渲染。 */}
                  #{readerPresence.value.id} · {readerPresence.value.category}
                  {readerPresence.value.date ? ` · ${readerPresence.value.date}` : ''}
                </div>
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                <button
                  type="button"
                  className="ghost-btn composer-chip"
                  style={{ fontSize: 12, padding: '4px 10px' }}
                  onClick={() => {
                    const next = !readerHistoryOpen;
                    setReaderHistoryOpen(next);
                    if (next && readerPresence.value) {
                      void loadReaderItemHistory(readerPresence.value.id);
                    }
                  }}
                >
                  <History size={13} />
                  {readerHistoryOpen ? '返回正文' : '版本历史'}
                </button>
                <button type="button" className="icon-btn" aria-label="关闭阅读弹窗" onClick={() => setActiveReaderNode(null)}>
                  <X size={16} />
                </button>
              </div>
            </div>

            {/* Conditional Attachment Strip: ONLY rendered when attachments exist; completely omitted when empty */}
            {readerPresence.value.attachments.length > 0 && (
              <div style={{ padding: '0 22px 14px', display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                {readerPresence.value.attachments.map((att) => (
                  <button
                    key={att.name}
                    className="ghost-btn composer-chip"
                    onClick={() => handleOpenAttachment(att.path, att.name)}
                    style={{ borderRadius: 'var(--radius-pill)', padding: '5px 12px', fontSize: 12 }}
                  >
                    <Paperclip size={12} />
                    <span className="mono">{att.name}</span>
                    <ExternalLink size={11} style={{ opacity: 0.6 }} />
                  </button>
                ))}
              </div>
            )}

            <div className="hairline" />

            {readerHistoryOpen ? (
              <div style={{ padding: '16px 22px 22px', overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
                {readerHistoryLoading && (
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>正在读取该条目的库内版本历史…</div>
                )}
                {!readerHistoryLoading && readerHistoryError && (
                  <div style={{ fontSize: 12.5, color: 'var(--accent-red)' }}>{readerHistoryError}</div>
                )}
                {!readerHistoryLoading && !readerHistoryError && readerHistoryVersions.length === 0 && (
                  <div style={{ fontSize: 12.5, color: 'var(--text-muted)' }}>
                    暂无历史版本（当前 v{readerHistoryCurrentVer ?? 1}）
                  </div>
                )}
                {!readerHistoryLoading &&
                  !readerHistoryError &&
                  readerHistoryVersions.map((ver) => {
                    const expanded = readerHistoryExpandedId === ver.historyId;
                    const isStaticMerge = ver.action === 'static-merge';
                    return (
                      <div
                        key={ver.historyId}
                        style={{
                          padding: 0,
                          borderRadius: 'var(--radius-control)',
                          background: 'var(--surface-subtle)',
                          border: `1px solid ${expanded ? 'var(--border-strong)' : 'var(--hairline)'}`,
                          overflow: 'hidden',
                          transition: 'border-color 0.18s ease',
                        }}
                      >
                        <div style={{ padding: '10px 13px', display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                          <div>
                            <div className="mono" style={{ fontSize: 12, fontWeight: 600 }}>
                              v{ver.version} · {ver.action} · {ver.actor || 'system'}
                            </div>
                            <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                              {formatMaintTime(ver.archivedAt)}
                              {ver.reason ? ` · ${ver.reason}` : ''}
                            </div>
                          </div>
                          <div style={{ display: 'flex', gap: 6 }}>
                            <button
                              type="button"
                              className="ghost-btn"
                              style={{ fontSize: 11.5, padding: '4px 9px' }}
                              onClick={() => setReaderHistoryExpandedId(expanded ? null : ver.historyId)}
                            >
                              {expanded ? '收起原文' : '预览原文'}
                            </button>
                            <button
                              type="button"
                              className="ghost-btn"
                              style={{ fontSize: 11.5, padding: '4px 9px' }}
                              disabled={readerRestoringId !== null}
                              onClick={() => void handleRestoreReaderHistory(ver, isStaticMerge)}
                            >
                              <RotateCcw size={11} />
                              {readerRestoringId === ver.historyId
                                ? '恢复中…'
                                : isStaticMerge && ver.relatedIds.length > 0
                                  ? `回滚并恢复 ${ver.relatedIds.length} 条源记忆`
                                  : '恢复此版'}
                            </button>
                          </div>
                        </div>
                        <div className="accordion-grid" data-open={expanded}>
                          <div className="accordion-inner">
                            <div style={{ padding: '0 13px 12px' }}>
                              <pre
                                className="bubble-selectable mono"
                                style={{
                                  margin: 0,
                                  padding: 11,
                                  borderRadius: 'var(--radius-sm)',
                                  background: 'var(--bg-terminal)',
                                  border: '1px solid var(--hairline)',
                                  fontSize: 12,
                                  lineHeight: 1.65,
                                  whiteSpace: 'pre-wrap',
                                  maxHeight: 240,
                                  overflowY: 'auto',
                                }}
                              >
                                {ver.body || '(空正文)'}
                              </pre>
                            </div>
                          </div>
                        </div>
                      </div>
                    );
                  })}
              </div>
            ) : (
              <div
                className="bubble-selectable"
                style={{
                  padding: '18px 22px 24px',
                  overflowY: 'auto',
                  whiteSpace: 'pre-wrap',
                  lineHeight: 1.75,
                  fontSize: 14,
                  color: 'var(--text-primary)',
                }}
              >
                {readerPresence.value.markdown}
              </div>
            )}
          </div>
        </div>
      )}

      {/* 左上角运行与沉降仪表盘浮岛（原先在左下，会跟底部控制岛挤在同一带） */}
      <div
        className="glass-island enter-top"
        style={{
          position: 'fixed',
          left: navCollapsed ? 96 : 244,
          // 与顶部切换岛同一水平线：切换岛在 top 48 上下，这里让两者顶部对齐
          top: 52,
          width: metricsExpanded ? 308 : 'auto',
          padding: metricsExpanded ? '12px 14px' : '5px 10px 5px 12px',
          borderRadius: metricsExpanded ? 18 : 999,
          zIndex: 'var(--z-page-overlay)',
          pointerEvents: 'auto',
          display: 'flex',
          flexDirection: 'column',
          gap: metricsExpanded ? 10 : 0,
          transition: 'left 0.26s var(--spring), width 0.24s var(--spring), padding 0.22s var(--spring), border-radius 0.22s var(--spring)',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
          {/* ⚠️ 2026-12-09 按 W3C ARIA APG disclosure 模式补齐：
              aria-expanded 同步状态（CSS 也能靠 [aria-expanded] 选）、aria-controls 指向被控区域；
              chevron 方向跟 aria-expanded 一致（收起朝下=点了会展开，展开朝上=点了会收起），
              且套圆圈 —— 裸三角容易被读成装饰而不是可点控件。
              命中区垫到 28px 高：原来 13px 图标 + 12px 字号的可点范围太小。 */}
          <button
            type="button"
            aria-expanded={metricsExpanded}
            aria-controls="uc-metrics-panel"
            onClick={toggleMetrics}
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              minHeight: 28,
              padding: '2px 4px',
              fontSize: 12,
              fontWeight: 600,
              color: 'var(--text-primary)',
              background: 'transparent',
              cursor: 'pointer',
              whiteSpace: 'nowrap',
            }}
            title={metricsExpanded ? '收起运行仪表盘' : '展开运行仪表盘'}
          >
            <Activity size={13} color="var(--accent-green)" aria-hidden />
            <span>运行里程</span>
            {!metricsExpanded && (
              <span className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)', fontWeight: 400 }}>
                {formatHours(runtimeMetrics.totalHours)}
              </span>
            )}
            <span
              aria-hidden
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                justifyContent: 'center',
                width: 16,
                height: 16,
                borderRadius: 999,
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                color: 'var(--text-secondary)',
                flexShrink: 0,
              }}
            >
              {metricsExpanded ? <ChevronUp size={11} /> : <ChevronDown size={11} />}
            </span>
          </button>
          {metricsExpanded && (
            <button
              type="button"
              className="icon-btn"
              style={{ width: 28, height: 28 }}
              aria-label="调整沉降红线与提炼整理阈值"
              title="调整沉降红线与提炼整理阈值"
              onClick={() => setMaintOpen((v) => !v)}
            >
              <SlidersHorizontal size={12} aria-hidden />
            </button>
          )}
        </div>

        <div id="uc-metrics-panel" className="accordion-grid" data-open={metricsExpanded}>
          <div className="accordion-inner">
            <div style={{ display: 'flex', flexDirection: 'column', gap: 9 }}>
              <div
                className="mono"
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(3, minmax(0, 1fr))',
                  gap: 7,
                }}
              >
                {[
                  { label: '总运行', val: formatHours(runtimeMetrics.totalHours) },
                  { label: '本次开启', val: formatSessionDuration(runtimeMetrics.sessionMs) },
                  { label: '有效运行', val: formatHours(runtimeMetrics.effectiveHours) },
                ].map((m) => (
                  <div
                    key={m.label}
                    style={{
                      minWidth: 0,
                      padding: '7px 8px',
                      borderRadius: 'var(--radius-sm)',
                      background: 'var(--surface-subtle)',
                      border: '1px solid var(--hairline)',
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 4,
                    }}
                  >
                    <span
                      style={{
                        fontSize: 10.5,
                        lineHeight: 1.2,
                        color: 'var(--text-muted)',
                        whiteSpace: 'nowrap',
                      }}
                    >
                      {m.label}
                    </span>
                    <span
                      title={m.val}
                      style={{
                        fontSize: 12,
                        lineHeight: 1.25,
                        fontWeight: 600,
                        fontVariantNumeric: 'tabular-nums',
                        color: 'var(--text-primary)',
                        whiteSpace: 'nowrap',
                        overflow: 'hidden',
                        textOverflow: 'ellipsis',
                      }}
                    >
                      {m.val}
                    </span>
                  </div>
                ))}
              </div>

              <div style={{ display: 'flex', flexDirection: 'column', gap: 5 }}>
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    justifyContent: 'space-between',
                    gap: 8,
                    fontSize: 11,
                    lineHeight: 1.3,
                    color: 'var(--text-secondary)',
                    whiteSpace: 'nowrap',
                  }}
                >
                  <span>沉降红线 &lt;{sinkPct}% · 缓冲进度</span>
                  <span
                    className="mono"
                    style={{
                      flexShrink: 0,
                      fontVariantNumeric: 'tabular-nums',
                      color:
                        runtimeMetrics.bufferTotal >= runtimeMetrics.refineNoteCount
                          ? 'var(--accent-red)'
                          : 'var(--text-primary)',
                    }}
                  >
                    {runtimeMetrics.bufferTotal}/{runtimeMetrics.refineNoteCount}
                  </span>
                </div>
                <div style={{ height: 3, borderRadius: 3, background: 'var(--surface-track)', overflow: 'hidden' }}>
                  <div
                    style={{
                      width: `${Math.min(100, Math.round((runtimeMetrics.bufferTotal / Math.max(1, runtimeMetrics.refineNoteCount)) * 100))}%`,
                      height: '100%',
                      background:
                        runtimeMetrics.bufferTotal >= runtimeMetrics.refineNoteCount
                          ? 'var(--accent-red)'
                          : 'var(--accent-blue)',
                      transition: 'width 0.35s var(--spring)',
                    }}
                  />
                </div>
              </div>

              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  fontSize: 11,
                  lineHeight: 1.3,
                  color: 'var(--text-secondary)',
                  paddingTop: 2,
                }}
              >
                <span>
                  召回：{recallStatus ? (recallStatus.config.enabled ? '已开' : '未开') : '—'}
                </span>
                <span className="mono" style={{ color: 'var(--text-muted)', fontVariantNumeric: 'tabular-nums' }}>
                  {recallStatus ? `${recallStatus.activeSessions} 会话` : '离线'}
                </span>
              </div>
            </div>
          </div>
        </div>
      </div>

      {/* 恢复历史版本的确认弹窗（破坏性操作，必须二次确认；确认后才真的调 POST /bucket/:which/restore） */}
      {restorePresence.present && restorePresence.value && (
        <div
          className="backdrop-in"
          data-closing={restorePresence.closing || undefined}
          // ⚠️ 2026-12-09 修：补对话框语义 + 遮罩点击只判遮罩本身（原先点弹窗内容也会关）
          role="dialog"
          aria-modal="true"
          aria-labelledby="uc-restore-title"
          onClick={(e) => {
            if (e.target === e.currentTarget && !restoring) setPendingRestore(null);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 'min(430px, 92vw)', padding: 18, display: 'flex', flexDirection: 'column', gap: 12 }}
          >
            <div id="uc-restore-title" style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>确认恢复历史版本</div>
            <div style={{ fontSize: 12, lineHeight: 1.6, color: 'var(--text-secondary)' }}>
              将把「{restorePresence.value.memo.topic}」的正文换回 v{restorePresence.value.version.version}
              ，当前内容会先归档成一个新的历史版本（版本号 +1）。来源桶：{restorePresence.value.memo.owner === 'shared' ? 'user' : 'agent'}。
            </div>
            <div
              className="mono"
              style={{
                fontSize: 11,
                lineHeight: 1.5,
                color: 'var(--text-muted)',
                maxHeight: 96,
                overflow: 'auto',
                padding: 8,
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                whiteSpace: 'pre-wrap',
              }}
            >
              {restorePresence.value.version.content.slice(0, 400)}
              {restorePresence.value.version.content.length > 400 ? '…' : ''}
            </div>
            <div style={{ display: 'flex', gap: 8, justifyContent: 'flex-end' }}>
              <button
                className="ghost-btn"
                style={{ padding: '5px 12px', fontSize: 12 }}
                disabled={restoring}
                onClick={() => setPendingRestore(null)}
              >
                取消
              </button>
              <button
                className="primary-btn"
                style={{ padding: '5px 12px', fontSize: 12 }}
                disabled={restoring}
                onClick={() => void handleConfirmRestore()}
              >
                {restoring ? '恢复中…' : '确认恢复'}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
