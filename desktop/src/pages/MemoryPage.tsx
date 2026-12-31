import { useEffect, useMemo, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import { Activity, ChevronDown, ChevronUp, History, Lock, PanelRightClose, PanelRightOpen, SlidersHorizontal, Sparkles } from 'lucide-react';
import { fetchEpisodicItems, fetchEventAnchors, fetchItemHistory, fetchMemoryItemDetail, fetchHandoverItems, fetchPoolItems, fetchUnifiedRecallStatus, fetchRecallHostSettings, restoreItemHistory, saveRecallHostSetting, openExternalPath } from '../api/client';
import type { EpisodicItem, EventAnchorItem, GraphMemoryEdge, GraphMemoryNode, HandoverItem, ItemHistoryEntry, MemoryRuntimeMetrics, OfficeMember, PermanentMemo, PoolKind, PoolMemoryItem, UnifiedRecallStatus } from '../api/types';
import { DatabaseManagerPanel } from '../components/DatabaseManagerPanel';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { VectorGraphView } from '../components/VectorGraphView';
import { formatHours, formatSessionDuration, type MaintTask, type MemoVersion, formatMaintTime, fetchMaintTasks, restoreMemoVersion, fetchMemoVersions } from './memory/memoryHelpers';
import { MemoryMaintenancePane } from './memory/MemoryMaintenancePane';
import { MemoryPoolPane } from './memory/MemoryPoolPane';
import { MemoryHandoverPane } from './memory/MemoryHandoverPane';
import { MemoryEpisodicPane } from './memory/MemoryEpisodicPane';
import { MemoryReaderPane } from './memory/MemoryReaderPane';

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
        <MemoryMaintenancePane
          maintPresence={maintPresence}
          setMaintOpen={setMaintOpen}
          onNotify={onNotify}
          reloadMaintTasks={reloadMaintTasks}
          sinkDraft={sinkDraft}
          setSinkDraft={setSinkDraft}
          needText={needText}
          needInvalid={needInvalid}
          setNeedText={setNeedText}
          savingCfg={savingCfg}
          setSavingCfg={setSavingCfg}
          needParsed={needParsed}
          onUpdateRuntimeMetrics={onUpdateRuntimeMetrics}
          runtimeMetrics={runtimeMetrics}
          recallCfgOpen={recallCfgOpen}
          setRecallCfgOpen={setRecallCfgOpen}
          recallStatus={recallStatus}
          maintLoading={maintLoading}
          maintTasks={maintTasks}
          maintError={maintError}
        />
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
        <MemoryPoolPane
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          selectedKinds={selectedKinds}
          toggleKind={toggleKind}
          poolSearch={poolSearch}
          setPoolSearch={setPoolSearch}
          setSortBy={setSortBy}
          redlineRef={redlineRef}
          sinkPct={sinkPct}
          lowHeatPool={lowHeatPool}
          sortBy={sortBy}
          filteredPool={filteredPool}
          setSelectedKinds={setSelectedKinds}
          highHeatPool={highHeatPool}
          expandedPoolId={expandedPoolId}
          setExpandedPoolId={setExpandedPoolId}
        />
      )}

      {/* Sub-View 3: Handover Archive — Filter by Agent Member Cards + Workspace, Sorted by Time Desc */}
      {subView === 'handover' && (
        <MemoryHandoverPane
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          members={members}
          handoverAgentCounts={handoverAgentCounts}
          handoverAgent={handoverAgent}
          setHandoverAgent={setHandoverAgent}
          setHandoverWs={setHandoverWs}
          handoverWs={handoverWs}
          handoverWorkspaces={handoverWorkspaces}
          handoverSearch={handoverSearch}
          setHandoverSearch={setHandoverSearch}
          filteredHandovers={filteredHandovers}
          openHandoverReader={openHandoverReader}
        />
      )}

      {/* Sub-View 4: Episodic Memory & Event Anchors — 760px Single-Column Stream */}
      {subView === 'episodic' && (
        <MemoryEpisodicPane
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          episodicMode={episodicMode}
          setEpisodicMode={setEpisodicMode}
          eventStatusFilter={eventStatusFilter}
          setEventStatusFilter={setEventStatusFilter}
          members={members}
          episodicOwnerFilter={episodicOwnerFilter}
          setEpisodicOwnerFilter={setEpisodicOwnerFilter}
          episodicVisFilter={episodicVisFilter}
          setEpisodicVisFilter={setEpisodicVisFilter}
          episodicSearch={episodicSearch}
          setEpisodicSearch={setEpisodicSearch}
          filteredEventAnchors={filteredEventAnchors}
          expandedEventId={expandedEventId}
          setExpandedEventId={setExpandedEventId}
          filteredEpisodicItems={filteredEpisodicItems}
          expandedEpisodicId={expandedEpisodicId}
          setExpandedEpisodicId={setExpandedEpisodicId}
        />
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
        <MemoryReaderPane
          readerPresence={readerPresence}
          setActiveReaderNode={setActiveReaderNode}
          readerHistoryOpen={readerHistoryOpen}
          setReaderHistoryOpen={setReaderHistoryOpen}
          loadReaderItemHistory={loadReaderItemHistory}
          handleOpenAttachment={handleOpenAttachment}
          readerHistoryLoading={readerHistoryLoading}
          readerHistoryError={readerHistoryError}
          readerHistoryVersions={readerHistoryVersions}
          readerHistoryCurrentVer={readerHistoryCurrentVer}
          readerHistoryExpandedId={readerHistoryExpandedId}
          setReaderHistoryExpandedId={setReaderHistoryExpandedId}
          readerRestoringId={readerRestoringId}
          handleRestoreReaderHistory={handleRestoreReaderHistory}
        />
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
