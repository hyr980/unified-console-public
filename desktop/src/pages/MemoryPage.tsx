import { UcGlassSelect } from '../components/UcGlassSelect';
import { formatHours, formatSessionDuration } from './memory/memoryHelpers';
import type { Row, Scope } from './memory/R2Data';
import { useEffect, useMemo, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import {
  Activity,
  RefreshCw,
  ChevronDown,
  ChevronUp,
  History,
  Lock,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  SlidersHorizontal,
  Sparkles,
  X,
} from 'lucide-react';
import { openExternalPath, fetchRecallHostSettings, saveRecallHostSetting, type RecallHostSettings } from '../api/client';
import type { OfficeMember, GraphMemoryNode, PoolKind, HandoverItem } from '../api/types';
import { Browser, Reader, DatabaseContents, useRead, type Space, type Profile } from './memory/R2Data';
import { useLibrary } from './memory/useLibrary';
import { DatabaseManagerPanel } from '../components/DatabaseManagerPanel';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { VectorGraphView } from '../components/VectorGraphView';
import { MemoryMaintenancePane } from './memory/MemoryMaintenancePane';
import { MemoryPoolPane } from './memory/MemoryPoolPane';
import { MemoryHandoverPane } from './memory/MemoryHandoverPane';
import { MemoryEpisodicPane } from './memory/MemoryEpisodicPane';
import { MemoryReaderPane } from './memory/MemoryReaderPane';

function sourceScope(r: Row, allowed=true): Scope {
  return {
    profile: 'desktop',
    workspace: r.workspaceId || r.workspace || '',
    selector: r.selector,
    path: r.selector || r.workspace || '',
    canWrite: allowed && r.writable !== false,
    canPermanent: allowed && r.writable !== false,
  };
}
interface MemoryPageProps {
  navCollapsed: boolean;
  instanceKey?: string;
  initialPermanentMember?: string | null;
  members: OfficeMember[];
  onNotify: (msg: string) => void;
}
export function MemoryPage({ navCollapsed, instanceKey='', initialPermanentMember, members, onNotify }: MemoryPageProps) {
  const [subView, setSubView] = useState<'graph' | 'pool' | 'handover' | 'episodic' | 'database'>('graph');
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
  const [permOpen, setPermOpen] = useState(true);
  const [permSharedMode, setPermSharedMode] = useState(false);
  const [selectedMemberId, setSelectedMemberId] = useState<OfficeMember['id'] | null>(
    initialPermanentMember ?? members[0]?.id ?? null,
  );
  const [recallHostSettings, setRecallHostSettings] = useState<RecallHostSettings | null>(null);
  const [recallBusy,setRecallBusy]=useState(false);
  const [recallReadFailed,setRecallReadFailed]=useState(false);
  const recallGeneration=useRef(0);
  const recallBusyRef=useRef(false);
  const currentInstance=useRef(instanceKey);currentInstance.current=instanceKey;
  const canToggleRecall=!!selectedMemberId && ['codex','fish','antigravity'].includes(selectedMemberId);
  useEffect(()=>{setRecallHostSettings(null);setRecallReadFailed(false);++recallGeneration.current;},[instanceKey]);
  useEffect(()=>{
    if(!instanceKey||!permOpen||permSharedMode||!canToggleRecall)return;
    let live=true;
    const load=async()=>{
      if(recallBusyRef.current)return;
      const gen=++recallGeneration.current;
      const value=await fetchRecallHostSettings();
      if(live&&gen===recallGeneration.current){setRecallReadFailed(value===null);if(value!==null)setRecallHostSettings(value);}
    };
    void load();window.addEventListener('focus',load);
    return()=>{live=false;window.removeEventListener('focus',load);};
  },[instanceKey,permOpen,permSharedMode,canToggleRecall,selectedMemberId]);
  const toggleMemberRecall=async()=>{
    const memberId=selectedMemberId;
    if(!memberId||!canToggleRecall||recallBusyRef.current||!instanceKey)return;
    const currentKey=instanceKey;
    recallBusyRef.current=true;setRecallBusy(true);++recallGeneration.current;
    try{
      const settings=recallHostSettings??await fetchRecallHostSettings();
      if(currentInstance.current!==currentKey)return;
      if(!settings){setRecallReadFailed(true);onNotify('读取被动召回设置失败，未修改');return;}
      const next=settings[memberId]!==true;
      const result=await saveRecallHostSetting(memberId,next);
      if(currentInstance.current!==currentKey)return;
      if(result.members){setRecallHostSettings(result.members);setRecallReadFailed(false);onNotify('已'+(next?'开启':'关闭')+'被动召回（下一轮生效）');}
      else{setRecallHostSettings(settings);onNotify(result.error??'被动召回设置保存失败');}
    }finally{recallBusyRef.current=false;setRecallBusy(false);}
  };
  const pendingEpisodeJump=useRef<string|null>(null);
  const [memoDrawer, setMemoDrawer] = useState<{ uid: string; mode: 'history' | 'edit' } | null>(null);
  const [maintOpen, setMaintOpen] = useState(false);
  const maintPresence = usePresence(maintOpen, 180);
  const [activeReaderNode, setActiveReaderNode] = useState<GraphMemoryNode | null>(null);
  const readerPresence = usePresence(activeReaderNode, 175);
  const [readerHistoryOpen, setReaderHistoryOpen] = useState(false);

  const [epoch, reload] = useState(0);
  const profiles = useRead<Profile[]>(instanceKey ? 'profiles' : '', {}, instanceKey);
  const active = profiles.data?.find((p) => p.key === 'desktop');
  const [scopeOpen, setScopeOpen] = useState(false);
  const scopeFilterRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    if (!scopeOpen) return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target) return;
      if (scopeFilterRef.current?.contains(target)) return;
      if (target.closest('[aria-controls="uc-scope-filter-panel"]')) return;
      if (target.closest('[role="listbox"]')) return;
      setScopeOpen(false);
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    return () => window.removeEventListener('pointerdown', onPointerDown, true);
  }, [scopeOpen]);
  const [tick, advance] = useState(0);
  useEffect(() => {
    const timer = setInterval(() => advance((n) => n + 1), metricsExpanded ? 15000 : 60000);
    return () => clearInterval(timer);
  }, [metricsExpanded]);
  const runtime = useRead<{ totalMs: number; sessionMs: number; effectiveHours: number }>(
    instanceKey ? 'runtime' : '',
    {},
    instanceKey + ':' + tick,
  );
  const runtimeLast=useRef<{key:string;value:typeof runtime.data}>({key:'',value:undefined});
  if(runtime.data) runtimeLast.current={key:instanceKey,value:runtime.data};
  const runtimeData=runtime.data??(runtimeLast.current.key===instanceKey?runtimeLast.current.value:undefined);
  const total = typeof runtimeData?.totalMs === 'number' ? formatHours(runtimeData.totalMs / 3600000) : '—';
  const profile = active?.key ?? '';
  const spaces = useRead<{
    workspaces: Space[];
    canInspect?: boolean;
    canWrite?: boolean;
    canPermanent?: boolean;
    globalOnly?: boolean;
  }>(profile ? 'spaces' : '', { profile }, instanceKey);
  const [ws, choose] = useState('');
  const globalOnly = spaces.data?.globalOnly;
  const list: Space[] = spaces.data?.workspaces.filter((w) => !w.archived) ?? [];
  const allWorkspaces: Space = { id: '', name: '全部工作区', absPath: '全部工作区', archived: false };
  // A desktop user is not an Agent. This selector only filters records; it never changes credentials.
  const space = spaces.data ? (list.find((w) => w.id === ws) ?? allWorkspaces) : undefined;
  const scope = {
    profile,
    workspace: space?.id ?? '',
    path: space?.absPath ?? '',
    selector: space?.selector ?? undefined,
    globalOnly,
    canInspect: spaces.data?.canInspect,
    canWrite: spaces.data?.canWrite,
    canPermanent: spaces.data?.canPermanent,
  };
  const key = JSON.stringify([scope, epoch]);
  const lib = useLibrary(scope, subView, members, epoch, instanceKey, !!space && !!active, spaces.data?.workspaces ?? []);
  const { permanentMemos, graphNodes, graphEdges, poolItems, handoverItems, episodicItems, eventAnchors } =
    lib;
  const handoverTotal = handoverItems.length;
  const workspaceLabels=useMemo(()=>Object.fromEntries((spaces.data?.workspaces??[]).flatMap(w=>[[w.id,w.absPath||w.name],[w.absPath,w.absPath||w.name]])),[spaces.data]);
  const graphStatus = lib.projectionError
    ? lib.projectionError + ' · 未投影 ' + graphNodes.length + ' 条'
    : graphNodes.length
      ? '语义投影 ' +
        (graphNodes.length - lib.missing) +
        ' 条' +
        (lib.missing ? ' · 外圈未投影 ' + lib.missing + ' 条' : '')
      : '当前范围暂无长期记忆';
  const problem =
    !instanceKey ? '记忆服务尚未就绪' : subView === 'graph'
      ? lib.error
      : profiles.error ||
        spaces.error ||
        lib.error ||
        (profiles.data && !active
          ? '本机用户身份未就绪'
          : spaces.data && !space
            ? '工作区目录未就绪'
            : '');
  const readerRow = lib.rows.find((r) => r.id === readerPresence.value?.displayId);
  const done = () => {
    setActiveReaderNode(null);
    reload((n) => n + 1);
    onNotify('新版本已保存');
  };
  const memberInitialized=useRef(members.length>0||!!initialPermanentMember);
  useEffect(() => {
    if(!memberInitialized.current && members.length){memberInitialized.current=true;setSelectedMemberId(members[0].id);}
  }, [members]);
  useEffect(() => {
    setActiveReaderNode(null);
    setMemoDrawer(null);
    setReaderHistoryOpen(false);
    setExpandedPoolId(null);
    setExpandedEpisodicId(null);
    setExpandedEventId(null);
    setSelectedKinds([]);
    setPoolSearch('');
    setHandoverSearch('');
    setHandoverWs('all');
    setHandoverAgent('all');
    setEpisodicOwnerFilter(pendingEpisodeJump.current??'all');
    pendingEpisodeJump.current=null;
    setEpisodicSearch('');
    setEpisodicVisFilter('all');
    setEventStatusFilter('all');
  }, [profile, scope.workspace]);
  useEffect(() => {
    setReaderHistoryOpen(false);
  }, [activeReaderNode?.displayId]);
  useEffect(() => {
    setActiveReaderNode(null);
    setMaintOpen(false);
    setScopeOpen(false);
    // Expanded mileage is a floating graph overlay; don't cover another view's controls.
    if (subView !== 'graph') setMetricsExpanded(false);
  }, [subView]);
  // Pool filter & sort state
  const [selectedKinds, setSelectedKinds] = useState<PoolKind[]>([]);
  const [sortBy, setSortBy] = useState<'heat' | 'time'>('heat');
  const [poolSearch, setPoolSearch] = useState('');
  const [expandedPoolId, setExpandedPoolId] = useState<string | null>(null);
  const redlineRef = useRef<HTMLDivElement | null>(null);

  // Handover filter state (by Agent member card + workspace, sorted by time desc)
  const [handoverAgent, setHandoverAgent] = useState<'all' | HandoverItem['authorId']>('all');
  const [handoverWs, setHandoverWs] = useState<string>('all');
  const [handoverSearch, setHandoverSearch] = useState('');

  // Episodic & Event Anchor filter state
  const [episodicMode, setEpisodicMode] = useState<'events' | 'items'>('events');
  const [eventStatusFilter, setEventStatusFilter] = useState<'all'|'active'|'archived'>('all');
  const [episodicOwnerFilter, setEpisodicOwnerFilter] = useState<string>('all');
  const [episodicVisFilter, setEpisodicVisFilter] = useState<'all' | 'shared_read' | 'private_only'>('all');
  const [episodicSearch, setEpisodicSearch] = useState('');
  const [expandedEventId, setExpandedEventId] = useState<string | null>(null);
  const [expandedEpisodicId, setExpandedEpisodicId] = useState<string | null>(null);

  useEffect(() => {
    if (initialPermanentMember) {
      setPermOpen(true);
      setPermSharedMode(false);
      setSelectedMemberId(initialPermanentMember);
    }
  }, [initialPermanentMember]);

  useEffect(() => {
    const close = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        if (activeReaderNode) setActiveReaderNode(null);
        else if (scopeOpen) setScopeOpen(false);
        else if (maintOpen) setMaintOpen(false);
        else if (metricsExpanded) toggleMetrics();
      }
    };
    window.addEventListener('keydown', close);
    return () => window.removeEventListener('keydown', close);
  }, [activeReaderNode, maintOpen, metricsExpanded, scopeOpen]);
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
        !item.displayId?.toLowerCase().includes(q) &&
        !item.workspace.toLowerCase().includes(q) &&
        !item.workspaceLabel?.toLowerCase().includes(q) &&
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
    return Array.from(counts.entries()).sort((a,b)=>b[1]-a[1]);
  }, [handoverItems,handoverAgent]);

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
          !h.workspace.toLowerCase().includes(q) &&
          !h.workspaceLabel?.toLowerCase().includes(q) &&
          !h.authorName.toLowerCase().includes(q) &&
          !h.displayId?.toLowerCase().includes(q)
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
        !ev.workspaceLabel?.toLowerCase().includes(q) &&
        !ev.eventSummary?.toLowerCase().includes(q) &&
        !ev.body?.toLowerCase().includes(q) &&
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
        !it.workspaceLabel?.toLowerCase().includes(q) &&
        !it.cues.some((c) => c.toLowerCase().includes(q))
      ) {
        return false;
      }
      return true;
    });
  }, [episodicItems, episodicOwnerFilter, episodicVisFilter, episodicSearch]);

  async function openHandoverReader(h: HandoverItem & { workspaceLabel?: string }) {
    const wsLabel = h.workspaceLabel || workspaceLabels[h.workspace] || h.workspace;
    const baseNode: GraphMemoryNode = {
      id: h.id,
      displayId: h.displayId,
      title: h.title,
      category: `交接 · ${wsLabel}`,
      date: h.date,
      heat: 100,
      tier: 'hot',
      x: 0.5,
      y: 0.5,
      cluster: 0,
      markdown: h.summary,
      attachments: [],
    };
    setActiveReaderNode(baseNode);
  }
  // Old pool red line is a visual filter only. It never changes backend retention.
  const sinkPct = 30;
  const highHeatPool = useMemo(
    () => filteredPool.filter((i) => i.heat >= sinkPct || i.heat < 0),
    [filteredPool, sinkPct],
  );
  const lowHeatPool = useMemo(
    () => filteredPool.filter((i) => i.heat >= 0 && i.heat < sinkPct),
    [filteredPool, sinkPct],
  );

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
        <div
          role="tablist"
          aria-label="记忆库视图"
          style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}
        >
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
            style={{
              width: 72,
              whiteSpace: 'nowrap',
              position: 'relative',
              zIndex: 'var(--z-content)',
              color: subView === 'graph' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setSubView('graph')}
          >
            向量图谱
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'pool'}
            className="segmented-btn composer-chip"
            style={{
              width: 72,
              whiteSpace: 'nowrap',
              position: 'relative',
              zIndex: 'var(--z-content)',
              color: subView === 'pool' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setSubView('pool')}
          >
            短期记忆
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'handover'}
            className="segmented-btn composer-chip"
            style={{
              width: 72,
              whiteSpace: 'nowrap',
              position: 'relative',
              zIndex: 'var(--z-content)',
              color: subView === 'handover' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setSubView('handover')}
          >
            交接
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'episodic'}
            className="segmented-btn composer-chip"
            style={{
              width: 72,
              whiteSpace: 'nowrap',
              position: 'relative',
              zIndex: 'var(--z-content)',
              color: subView === 'episodic' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setSubView('episodic')}
          >
            情景
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={subView === 'database'}
            className="segmented-btn composer-chip"
            style={{
              width: 72,
              whiteSpace: 'nowrap',
              position: 'relative',
              zIndex: 'var(--z-content)',
              color: subView === 'database' ? 'var(--text-primary)' : 'var(--text-secondary)',
            }}
            onClick={() => setSubView('database')}
          >
            数据库
          </button>
        </div>

        {subView !== 'graph' && (
          <button
            type="button"
            className={`icon-btn composer-chip ${scopeOpen || !!scope.workspace ? 'active' : ''}`}
            style={{ width: 28, height: 28, borderRadius: 999, position: 'relative' }}
            title={scope.workspace ? `当前工作区筛选：${space?.name || space?.absPath || scope.workspace}（点击切换）` : '筛选工作区（当前：全部工作区）'}
            aria-label="筛选工作区"
            aria-expanded={scopeOpen}
            aria-controls="uc-scope-filter-panel"
            onClick={() => {
              setMaintOpen(false);
              setScopeOpen((v) => !v);
            }}
          >
            <SlidersHorizontal size={13} />
            {!!scope.workspace && (
              <span
                aria-hidden
                style={{
                  position: 'absolute',
                  top: 3,
                  right: 3,
                  width: 6,
                  height: 6,
                  borderRadius: 999,
                  background: 'var(--accent-blue)',
                }}
              />
            )}
          </button>
        )}
        <button
          type="button"
          className={`icon-btn composer-chip ${maintOpen ? 'active' : ''}`}
          style={{ width: 28, height: 28, borderRadius: 999 }}
          aria-label="记忆维护任务"
          aria-expanded={maintOpen}
          aria-controls="uc-maint-panel"
          title="记忆维护任务"
          onClick={() => { setScopeOpen(false); setMaintOpen((v) => !v); }}
        >
          <Sparkles size={13} aria-hidden />
        </button>
      </div>

      {scopeOpen && subView !== 'graph' && (
        <div id="uc-scope-filter-panel" ref={scopeFilterRef} className="glass-island-strong enter-top-center r2-filters">
          <div className="r2-filters-head">
            <span>工作区筛选</span>
            <button type="button" className="icon-btn" aria-label="关闭工作区筛选" style={{ width: 22, height: 22 }} onClick={() => setScopeOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div className="r2-filters-row">
            <UcGlassSelect
              ariaLabel="工作区"
              value={scope.workspace}
              options={[{ value: '', label: '全部工作区' }, ...list.map((w) => ({ value: w.id, label: w.name || w.absPath }))]}
              disabled={!spaces.data}
              minWidth={220}
              onChange={(v) => {
                choose(v);
                setScopeOpen(false);
              }}
            />
            {!!scope.workspace && (
              <button
                type="button"
                className="ghost-btn"
                style={{ whiteSpace: 'nowrap', fontSize: 12, padding: '5px 10px' }}
                onClick={() => {
                  choose('');
                  setScopeOpen(false);
                }}
              >
                全部
              </button>
            )}
          </div>
        </div>
      )}
      {maintPresence.present && (
        <MemoryMaintenancePane maintPresence={maintPresence} setMaintOpen={setMaintOpen}>
          {space && active ? (
            <div className="r2">
              <Browser key={key} scope={scope} member={active.member} layer="maintenance" notify={onNotify} />
            </div>
          ) : (
            problem
          )}
        </MemoryMaintenancePane>
      )}
      {subView === 'graph' && (
        <VectorGraphView nodes={graphNodes} edges={graphEdges} onOpenNode={setActiveReaderNode} />
      )}

      {/* Sub-View 2: Competition Pool — 760px Single-Column Stream with Multi-Select Tags & <30% Red Alert */}
      {subView === 'pool' && (
        <MemoryPoolPane
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          loading={lib.viewLoading||(!space&&!problem)} error={lib.viewError} retry={lib.retryVisible}
          availableKinds={new Set(poolItems.map((i) => i.kind))}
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
      {subView === 'handover' && globalOnly && (
        <div className="glass-island r2-global-note">交接记录暂不可用，请检查本机用户身份。</div>
      )}
      {subView === 'handover' && !globalOnly && (
        <MemoryHandoverPane
          navCollapsed={navCollapsed}
          permOpen={permOpen}
          members={members}
          loading={lib.viewLoading||(!space&&!problem)} error={lib.viewError} retry={lib.retryVisible} workspaceLabels={workspaceLabels}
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
          loading={lib.viewLoading||(!space&&!problem)} error={lib.viewError} retry={lib.retryVisible} scope={scope}
          episodicOwnerIds={Array.from(new Set(episodicItems.map(it=>it.ownerAgentId)))}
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
          refresh={() => reload((n) => n + 1)}
          navCollapsed={navCollapsed}
          permOpen={permOpen}
        >
          {active && space ? (
            <DatabaseContents scope={scope} member={active.member} notify={(msg) => { onNotify(msg); reload(n => n + 1); }} />
          ) : (
            <div className="r2-message">{problem || '读取中…'}</div>
          )}
        </DatabaseManagerPanel>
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
                onSelect={(id) => {
                  setMemoDrawer(null);
                  setSelectedMemberId(id);
                }}
              />
            </div>
          </div>

          <div className="accordion-grid" data-open={!permSharedMode && !!selectedMemberId}>
            <div className="accordion-inner">
              {selectedMemberId && <div style={{display:'flex',alignItems:'center',justifyContent:'space-between',gap:6,padding:'7px 10px',borderRadius:'var(--radius-control)',background:'var(--surface-subtle)',border:'1px solid var(--hairline)',fontSize:12}}>
                {canToggleRecall ? <div style={{display:'flex',alignItems:'center',gap:5}}>
                  <span id="uc-member-passive-recall" style={{color:'var(--text-primary)'}}>被动召回</span>
                  <span style={{fontSize:10.5,color:'var(--text-muted)'}}>{recallReadFailed?'读取失败':recallHostSettings===null?'读取中':recallHostSettings[selectedMemberId]===undefined?'跟随宿主':''}</span>
                </div> : <span style={{color:'var(--text-secondary)'}}>情景记忆</span>}
                <div style={{display:'flex',alignItems:'center',gap:7}}>
                  <button type="button" className="composer-chip" style={{padding:'2px 8px',fontSize:11,border:'1px solid var(--hairline)',borderRadius:'var(--radius-pill)',whiteSpace:'nowrap'}}
                    title="跳转到该成员情景记忆" onClick={()=>{
                      const id=selectedMemberId;
                      if(scope.workspace) {pendingEpisodeJump.current=id;choose('');}
                      else pendingEpisodeJump.current=null;
                      setSubView('episodic');setEpisodicMode('items');setEpisodicOwnerFilter(id);setEpisodicVisFilter('all');setEpisodicSearch('');
                    }}>看情景</button>
                  {canToggleRecall && <button type="button" className="toggle-switch" role="switch" aria-labelledby="uc-member-passive-recall"
                    aria-checked={recallHostSettings?.[selectedMemberId]===true} data-checked={recallHostSettings?.[selectedMemberId]===true}
                    disabled={recallBusy||!instanceKey}
                    title={recallReadFailed?'点击重试读取，不会在读取失败时修改设置':recallHostSettings?.[selectedMemberId]===undefined?'未覆盖，跟随宿主；点击后保存明确设置':'下一轮对话生效'}
                    onClick={()=>void toggleMemberRecall()}/>}
                </div>
              </div>}
            </div>
          </div>
          {lib.overviewError ? (
            <div className="r2-empty" role="alert">
              {visiblePermanentMemos.length ? '永久层刷新失败，仍显示上次内容' : '永久层读取失败'} · {lib.overviewError}
              <button className="ghost-btn" onClick={()=>reload(n=>n+1)}>重试</button>
            </div>
          ) : !visiblePermanentMemos.length && (
            <small className="r2-empty">
              {!instanceKey ? "记忆服务尚未就绪" :
                (lib.loading ? '读取中…' : permSharedMode ? '暂无共享永久记忆' : '当前范围暂无个人永久记忆')}
            </small>
          )}
          <div className="accordion-grid" data-open={visiblePermanentMemos.length > 0}>
            <div className="accordion-inner">
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                {!permSharedMode && <div className="hairline" style={{ marginBottom: 2 }} />}
                {visiblePermanentMemos.map((memo) => {
                  const drawerMode = memoDrawer?.uid === memo.uid ? memoDrawer.mode : null;
                  const histOpen = drawerMode === 'history';
                  const editOpen = drawerMode === 'edit';
                  const drawerOpen = drawerMode !== null;
                  const isLocked = Boolean(memo.locked);
                  const canEditMemo =
                    !isLocked &&
                    scope.canPermanent === true &&
                    memo.row.status === 'active' &&
                    memo.row.writable !== false &&
                    !memo.row.pendingSemanticReview &&
                    Number.isInteger(memo.row.version) &&
                    Number.isInteger(memo.row.revision);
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
                      <div
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'space-between',
                          gap: 6,
                          marginBottom: 4,
                        }}
                      >
                        <span
                          style={{
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 5,
                            fontSize: 11.5,
                            color: 'var(--accent-blue)',
                            fontWeight: isLocked ? 600 : 500,
                          }}
                        >
                          {isLocked && <Lock size={11} />}
                          {memo.topic}
                        </span>
                        {isLocked ? (
                          <span
                            className="mono"
                            title={
                              memo.source
                                ? `Git 正本：${memo.source}（只读锁定，不计入注入预算）`
                                : '系统内置只读'
                            }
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
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 3, flexShrink: 0 }}>
                            {canEditMemo && (
                              <button
                                type="button"
                                className={`icon-btn ${editOpen ? 'active' : ''}`}
                                style={{ width: 20, height: 20 }}
                                title={editOpen ? '关闭编辑' : '编辑此条永久记忆'}
                                onClick={() => setMemoDrawer((cur) => (cur?.uid === memo.uid && cur.mode === 'edit' ? null : { uid: memo.uid, mode: 'edit' }))}
                              >
                                <Pencil size={11} />
                              </button>
                            )}
                            <button
                              type="button"
                              className={`icon-btn ${histOpen ? 'active' : ''}`}
                              style={{ width: 20, height: 20 }}
                              title={histOpen ? '收起历史版本' : '查看历史版本并恢复'}
                              onClick={() => setMemoDrawer((cur) => (cur?.uid === memo.uid && cur.mode === 'history' ? null : { uid: memo.uid, mode: 'history' }))}
                            >
                              <History size={11} />
                            </button>
                          </div>
                        )}
                      </div>
                      <div
                        className="bubble-selectable"
                        style={{
                          fontSize: 12,
                          lineHeight: 1.55,
                          color: 'var(--text-primary)',
                          whiteSpace: isLocked ? 'pre-wrap' : undefined,
                          maxHeight: isLocked && !drawerOpen ? 120 : undefined,
                          overflow: isLocked && !drawerOpen ? 'hidden' : undefined,
                        }}
                      >
                        {memo.content}
                      </div>
                      {isLocked && (
                        <div
                          style={{
                            marginTop: 6,
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 8,
                            fontSize: 10.5,
                            color: 'var(--text-muted)',
                          }}
                        >
                          <span
                            className="mono"
                            style={{
                              minWidth: 0,
                              flex: 1,
                              overflow: 'hidden',
                              textOverflow: 'ellipsis',
                              whiteSpace: 'nowrap',
                            }}
                            title={memo.source || 'prompts/opening.md'}
                          >
                            {memo.source || 'prompts/opening.md'}
                          </span>
                          <button
                            className="ghost-btn"
                            style={{ padding: '1px 7px', fontSize: 10.5, flexShrink: 0 }}
                            onClick={() => setMemoDrawer((cur) => (cur?.uid === memo.uid ? null : { uid: memo.uid, mode: 'history' }))}
                          >
                            {drawerOpen ? '收起' : '展开全文'}
                          </button>
                        </div>
                      )}
                      {!isLocked && (
                        <div className="accordion-grid" data-open={drawerOpen}>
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
                              {drawerOpen && drawerMode && (
                                <div className="r2 inline-version">
                                  <Reader
                                    key={memo.uid+':'+drawerMode+':'+(memo.row.revision??memo.row.version??'')}
                                    embedded
                                    start={drawerMode}
                                    r={memo.row}
                                    scope={sourceScope(memo.row, scope.canPermanent===true)}
                                    member={memo.row.member ?? '本机用户'}
                                    layer="permanent"
                                    done={() => { setMemoDrawer(null); done(); }}
                                  />
                                </div>
                              )}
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
      {readerPresence.present &&
        readerPresence.value &&
        lib.rows.some((r) => r.id === readerPresence.value?.displayId) && (
          <MemoryReaderPane
            readerPresence={readerPresence}
            setActiveReaderNode={setActiveReaderNode}
            readerHistoryOpen={readerHistoryOpen}
            setReaderHistoryOpen={setReaderHistoryOpen}

            history={
              subView === 'graph' &&
              readerRow && (
                <div className="r2 inline-version" style={{ padding: '12px 22px 20px' }}>
                  <Reader
                    embedded
                    start="history"
                    r={readerRow}
                    scope={sourceScope(readerRow, scope.canWrite===true)}
                    member={readerRow.member ?? '本机用户'}
                    layer="long_term"
                    done={done}
                  />
                </div>
              )
            }
            editor={subView==='graph' && readerRow && scope.canWrite===true && readerRow.status==='active' && readerRow.writable!==false && !readerRow.pendingSemanticReview && Number.isInteger(readerRow.version) && Number.isInteger(readerRow.revision) ? (
              <div className="r2 inline-version" style={{ padding: '14px 22px 20px' }}><Reader key={readerRow.id+':edit'} embedded start="edit" r={readerRow} scope={sourceScope(readerRow,true)} member={readerRow.member??''} layer="long_term" done={done}/></div>
            ) : undefined}
            handleOpenAttachment={handleOpenAttachment}
          />
        )}

      {/* 左上角运行与沉降仪表盘浮岛（原先在左下，会跟底部控制岛挤在同一带） */}
      <div
        className="glass-island enter-top r2-mileage"
        data-open={metricsExpanded}
        style={{
          position: 'fixed',
          left: navCollapsed ? 96 : 244,
          // 与顶部切换岛同一水平线：切换岛在 top 48 上下，这里让两者顶部对齐
          top: metricsExpanded ? 96 : 52,
          width: metricsExpanded ? 308 : 'auto',
          padding: metricsExpanded ? '12px 14px' : '5px 10px 5px 12px',
          borderRadius: metricsExpanded ? 18 : 999,
          zIndex: 'var(--z-page-overlay)',
          pointerEvents: 'auto',
          display: 'flex',
          flexDirection: 'column',
          gap: metricsExpanded ? 10 : 0,
          transition:
            'left 0.26s var(--spring), width 0.24s var(--spring), padding 0.22s var(--spring), border-radius 0.22s var(--spring)',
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
            <span className="mileage-title">运行里程</span>
            {!metricsExpanded && (
              <span
                className="mono"
                style={{ fontSize: 11, color: 'var(--text-secondary)', fontWeight: 400 }}
              >
                {total}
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
                  { label: '总运行', val: total },
                  {
                    label: '本次开启',
                    val:
                      typeof runtimeData?.sessionMs === 'number'
                        ? formatSessionDuration(runtimeData.sessionMs)
                        : '—',
                  },
                  {
                    label: '有效运行',
                    val:
                      typeof runtimeData?.effectiveHours === 'number'
                        ? formatHours(runtimeData.effectiveHours)
                        : '—',
                  },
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

              {subView === 'graph' && <div className="r2-summary">
                <span>{lib.loading ? '读取中…' : graphStatus}</span>
                <button
                  className="icon-btn composer-chip"
                  title="刷新记忆"
                  aria-label="刷新记忆"
                  onClick={() => {
                    reload((n) => n + 1);
                    advance((n) => n + 1);
                  }}
                >
                  <RefreshCw size={13} />
                </button>
              </div>}
              {runtime.error && <small>{runtime.error}</small>}
            </div>
          </div>
        </div>
      </div>
      {(problem || lib.skipped > 0 || lib.projectionError) && !metricsExpanded && (
        <div className="glass-island r2-warning" style={{ left: navCollapsed ? 96 : 244 }}>
          {problem || lib.projectionError || lib.skipped + ' 个工作区授权未匹配'}
        </div>
      )}
    </div>
  );
}
