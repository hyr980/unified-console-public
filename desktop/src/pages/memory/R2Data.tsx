import { UcGlassSelect } from '../../components/UcGlassSelect';
import { useState, useEffect, useRef } from 'react';
import { Search, RefreshCw, ChevronLeft, ChevronRight, History, Link2, FileText, Pencil, Info, ArrowLeft, ChevronDown, BookOpen, Clock3, Anchor, Tags, MessageSquare, ClipboardList, Settings2, X } from 'lucide-react';
import { MemoryMarkdown } from '../../components/MemoryMarkdown';
import { getTauriInvoke } from '../../utils/tauriGlobal';
import './r2.css';

export type Profile = { initial: string; key: string; member: string };
export type Space = {
  selector?: string | null;
  id: string;
  name: string;
  absPath: string;
  archived: boolean;
};
export type Scope = {
  selector?: string;
  canInspect?: boolean;
  canWrite?: boolean;
  canPermanent?: boolean;
  globalOnly?: boolean;
  path: string;
  profile: string;
  workspace: string;
};
export type Row = {
  readerProfile?: string;
  readerMember?: string;
  selector?: string;
  writable?: boolean;
  layer?: string;
  updatedAt?: number;
  id: string;
  body?: string;
  title?: string;
  member?: string;
  workspace?: string;
  workspaceId?: string;
  sourceAuthor?: string;
  status?: string;
  version?: number;
  revision?: number;
  versionId?: string;
  temperature?: string;
  heat?: number;
  pendingSemanticReview?: boolean;
  createdAt?: number;
  createdAtMs?: number;
  eventTimeMs?: number;
  eventCreatedAt?: number;
  episodeCreatedAt?: number;
  eventSummary?: string;
  cues?: string[];
  parentEventId?: string;
  emotionSnapshot?: Record<string, unknown> | null;
  origin?: string;
  role?: string;
  captureMode?: string;
  sourceStatus?: string;
  current?: boolean;
  historyId?: string;
  sourceId?: string;
  targetId?: string;
  kind?: string;
  stance?: string;
  sourceArchived?: boolean;
  targetArchived?: boolean;
  redacted?: boolean;
  readyTasks?: string[];
};
type Page = { items: Row[]; total: number };
const layers = {
  short_term: '短期',
  long_term: '长期',
  permanent: '永久',
  episodic: '情景',
  event: '事件',
  topic: '主题',
  transcript: '原话',
  handover: '交接',
  maintenance: '维护',
};
type Layer = keyof typeof layers;
export async function call<T>(op: string, args: object = {}): Promise<T> {
  const invoke = getTauriInvoke();
  if (!invoke) throw Error('请在统一控制台桌面端打开记忆库');
  return invoke<T>('memory_r2', { op, args });
}
export function useRead<T>(op: string, args: object, epoch: number | string = 0) {
  const key = JSON.stringify({ op, args, epoch });
  const [state, set] = useState<{ key: string; data?: T; error?: string }>({
    key: '',
  });
  useEffect(() => {
    let live = true;
    if (op)
      call<T>(op, JSON.parse(key).args).then(
        (data) => {
          if (live) set({ key, data });
        },
        (e) => {
          if (live) set({ key, error: String(e) });
        },
      );
    return () => {
      live = false;
    };
  }, [key, op]);
  return state.key === key ? state : { key };
}
export function time(r: Row) {
  const n = r.eventTimeMs ?? r.createdAtMs ?? r.createdAt;
  return n ? new Date(n).toLocaleString('zh-CN', { hour12: false }) : '';
}
function Message({ error, text, retry }: { error?: string; text?: string; retry?: () => void }) {
  return (
    <div className="r2-message" role={error ? 'alert' : 'status'}>
      <span>{error || text || '正在读取…'}</span>
      {error && retry && <button type="button" className="ghost-btn" onClick={retry}>重新读取</button>}
    </div>
  );
}

const PAGE_SIZE = 30;
function Pager({ offset, total, move }: { offset: number; total: number; move: (n: number) => void }) {
  return (
    <footer className="r2-pager">
      <small className="mono">
        {total ? offset + 1 : 0}–{Math.min(total, offset + PAGE_SIZE)} / {total}
      </small>
      <button type="button" className="icon-btn" title="上一页" aria-label="上一页" disabled={!offset} onClick={() => move(Math.max(0, offset - PAGE_SIZE))}>
        <ChevronLeft size={16} />
      </button>
      <button type="button" className="icon-btn" title="下一页" aria-label="下一页" disabled={offset + PAGE_SIZE >= total} onClick={() => move(offset + PAGE_SIZE)}>
        <ChevronRight size={16} />
      </button>
    </footer>
  );
}

function preview(r: Row, layer: Layer) {
  return (layer !== 'short_term' && r.title) || r.body || r.id;
}
function recordMember(r: Row) {
  return r.member === 'shared' ? '共享' : r.member;
}
const statusLabel = (s?: string) => s === 'active' ? '有效' : s === 'archived' ? '已归档' : s === 'superseded' ? '已替换' : s === 'deleted' ? '已删除' : s;
const originLabel = (s?: string) => s === 'machine_injection' ? '机器注入' : s === 'actual_speech' ? '实际对话' : s === 'explicit_source' ? '明确来源' : s === 'unknown_purpose' ? '用途未知' : s;

export function Browser({ scope, member, layer, notify, refreshEpoch = 0 }: {
  scope: Scope; member: string; layer: Layer; notify: (s: string) => void; refreshEpoch?: number;
}) {
  const [query, search] = useState(''),
    [input, type] = useState(''),
    [offset, move] = useState(0),
    [id, select] = useState(''),
    [epoch, reload] = useState(0);
  const [detailOpen, setDetailOpen] = useState(false);
  const op = layer === 'handover' || layer === 'transcript' || layer === 'maintenance' ? layer : 'list';
  const blocked = (op === 'handover' && scope.globalOnly) || (op === 'maintenance' && scope.canInspect === false);
  const retry = () => reload(n => n + 1);
  const { data, error } = useRead<Page & { handovers?: Row[]; buckets?: Row[] }>(
    blocked || op === 'maintenance' ? '' : op,
    { ...scope, layer, query: op === 'handover' ? '' : query, offset: op === 'handover' ? 0 : offset },
    epoch + refreshEpoch,
  );

  if (op === 'handover' && scope.globalOnly) return <Message text="全局只读范围不包含工作区交接记录" />;
  if (op === 'maintenance') return <MaintenancePanel scope={scope} member={member} notify={notify} />;

  const handovers = Array.isArray(data?.handovers) ? data.handovers
    .filter(r => [r.id, r.member, r.body, r.title].some(v => v?.toLowerCase().includes(query.toLowerCase())))
    .sort((a, b) => (b.createdAtMs ?? 0) - (a.createdAtMs ?? 0)) : undefined;
  const rows = op === 'handover' ? handovers?.slice(offset, offset + PAGE_SIZE) : data?.items;
  const total = op === 'handover' ? handovers?.length : data?.total;
  const valid = Array.isArray(rows) && typeof total === 'number' && Number.isSafeInteger(total) && total >= 0;
  const current = valid ? rows.find(r => r.id === id) ?? rows[0] : undefined;

  function reset(q: string) {
    move(0); select(''); search(q); setDetailOpen(false);
  }

  useEffect(() => {
    const trimmed = input.trim();
    if (trimmed === query) return;
    if (!trimmed) {
      reset('');
      return;
    }
    const timer = window.setTimeout(() => reset(trimmed), 260);
    return () => window.clearTimeout(timer);
  }, [input, query]);

  return (
    <div className="r2-grid" data-reader-focus={detailOpen}>
      <aside className="r2-list" aria-label={layers[layer] + '记录列表'}>
        <form className="r2-search git-repo-nav-search" onSubmit={e => { e.preventDefault(); reset(input.trim()); }}>
          <input type="search" aria-label={'搜索' + layers[layer]} placeholder={'搜索' + layers[layer] + '…'}
            value={input}
            onChange={e => type(e.target.value)}
          />
          {input && (
            <button type="button" className="icon-btn" title="清空搜索" aria-label="清空搜索" onClick={() => { type(''); reset(''); }}>
              <X size={13} />
            </button>
          )}
          <button type="submit" className="icon-btn" title="搜索" aria-label="搜索"><Search size={15} /></button>
        </form>
        <div className="r2-rows" key={offset + ':' + query} aria-busy={!data && !error}>
          {!valid ? (
            <Message error={error || (data ? '列表响应格式不支持' : '')} retry={retry} />
          ) : !rows.length ? (
            <Message text={query ? '未找到匹配记录' : '当前范围没有记录'} />
          ) : rows.map(r => (
            <button type="button" key={r.id} className={'r2-record glass-card-hover' + (r === current ? ' active' : '')}
              aria-pressed={r === current} onClick={() => { select(r.id); setDetailOpen(true); }}>
              <span className="r2-record-preview">{preview(r, layer)}</span>
              <small className="r2-record-meta">
                {[recordMember(r), time(r), r.pendingSemanticReview ? '待复核' : statusLabel(r.status ?? r.sourceStatus)].filter(Boolean).join(' · ')}
              </small>
              <small className="mono r2-record-id">{r.id}</small>
            </button>
          ))}
        </div>
        <Pager offset={offset} total={valid ? total : 0}
          move={n => { move(n); select(''); setDetailOpen(false); }} />
      </aside>
      <div className="r2-reading-area">
        {current ? (
          <Reader key={current.id + ':' + (current.revision ?? current.version ?? '')} r={current} scope={scope}
            layer={layer} member={member} onBack={() => setDetailOpen(false)}
            done={() => { notify('新版本已保存'); retry(); }} />
        ) : (
          <Message text={error ? '列表读取失败，重新读取后选择记录' : !valid ? '正在读取记录…' : '没有可阅读的记录'} />
        )}
      </div>
    </div>
  );
}

export function Reader({ start = 'body', embedded = false, r, scope, member, layer, done, onBack }: {
  start?: string; embedded?: boolean; r: Row; scope: Scope; member: string; layer: Layer; done: () => void; onBack?: () => void;
}) {
  const [tab, show] = useState(start),
    [offset, move] = useState(0),
    [draft, edit] = useState(r.body ?? ''),
    [busy, lock] = useState(false),
    [failure, fail] = useState('');
  const [restore, confirm] = useState('');
  const [metadataOpen, setMetadataOpen] = useState(false);
  const [raw, setRaw] = useState(false);
  const [epoch, reload] = useState(0);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => {
    show(start);
    move(0);
    confirm('');
    if (start === 'edit') edit(r.body ?? '');
  }, [start, r.id, r.body]);
  const related = tab === 'history' || tab === 'lineage';
  const { data, error } = useRead<Page>(related ? tab : '', { ...scope, id: r.id, offset }, epoch);
  const ordinary = ['permanent', 'long_term', 'short_term'].includes(layer);
  // Native desktop owner uses the separately authenticated fixed desktop principal.
  // Ordinary host principals retain the original owner restriction; no browser-side authority inferred.
  const writable = ordinary && scope.canWrite !== false && r.writable !== false && !scope.globalOnly &&
    (layer !== 'permanent' || scope.canPermanent !== false) &&
    (r.member === member || (scope.profile === 'desktop' && scope.canWrite === true)) &&
    r.status === 'active' && Number.isInteger(r.version) && Number.isInteger(r.revision) && !r.pendingSemanticReview;
  async function save() {
    if (!writable || busy) return;
    fail(''); lock(true);
    try {
      await call(restore ? 'restore' : 'edit', { ...scope, id: r.id, version: r.version, revision: r.revision, historyId: restore, body: draft });
      if (mounted.current) { confirm(''); show('body'); done(); }
    } catch (e) {
      if (mounted.current) fail(String(e) + ' · 请重新读取后核对，再决定是否重试。');
    } finally {
      if (mounted.current) lock(false);
    }
  }

  const status = statusLabel(r.status ?? r.sourceStatus);
  const summary = [recordMember(r), time(r), status, r.version != null ? 'v' + r.version : undefined].filter(Boolean).join(' · ');
  const details: [string, string | number | undefined | false][] = [
    ['记录 ID', r.id], ['工作区', r.workspace || r.workspaceId || (r.workspace === '' ? '全局' : '')],
    ['来源作者', r.sourceAuthor], ['修订', r.revision],
    ['温度', r.temperature === 'hot' ? '热' : r.temperature === 'cold' ? '冷' : r.temperature ? '未知' : undefined],
    ['热度', typeof r.heat === 'number' ? Math.round(r.heat * 100) + '%' : undefined],
    ['角色', r.role], ['来源', originLabel(r.origin)], ['采集模式', r.captureMode],
    ['源状态', statusLabel(r.sourceStatus)], ['可见性', r.redacted && '部分隐藏'],
  ];
  const tabs = [
    ['body', '正文', FileText],
    ...(ordinary ? [['history', '版本', History], ['lineage', '关联', Link2]] as const : []),
    ...(writable ? [['edit', '编辑', Pencil]] as const : []),
  ] as const;

  return (
    <article className="r2-reader">
      {!embedded && (
      <div className="r2-reader-head">
        <div className="r2-reader-heading">
          {onBack && <button type="button" className="icon-btn r2-back" aria-label="返回记录列表" title="返回记录列表" onClick={onBack}><ArrowLeft size={16} /></button>}
          <div className="r2-reader-title">
            <h2>{(layer !== 'short_term' && r.title) || layers[layer] + '记录'}</h2>
            {summary && <small>{summary}</small>}
          </div>
          <button type="button" className={'icon-btn' + (metadataOpen ? ' active' : '')} aria-label="记录详细信息" title="记录详细信息"
            aria-expanded={metadataOpen} onClick={() => setMetadataOpen(v => !v)}><Info size={17} /></button>
        </div>
        <div className="r2-reader-actions">
          <nav className="segmented" aria-label="记录视图">
            {tabs.map(([s, label, Icon]) => <button type="button" className={'segmented-btn' + (tab === s ? ' active' : '')}
              disabled={busy} key={s} aria-pressed={tab === s}
              onClick={() => { show(s); move(0); confirm(''); if (s === 'edit') edit(r.body ?? ''); }}>
              <Icon size={13} aria-hidden />{label}
            </button>)}
          </nav>
          {tab === 'body' && typeof r.body === 'string' && <button type="button" className="ghost-btn composer-chip" aria-pressed={raw}
            onClick={() => setRaw(v => !v)}>{raw ? '阅读' : '原文'}</button>}
        </div>
        {metadataOpen && <dl className="r2-record-details enter-swap">
          {details.filter(([, value]) => value !== undefined && value !== false && value !== '').map(([label, value]) => (
            <div key={label}><dt>{label}</dt><dd>{String(value)}</dd></div>
          ))}
        </dl>}
      </div>
      )}
      <div className="r2-reader-scroll bubble-selectable" key={tab}>
        {r.pendingSemanticReview && <p className="r2-review-note" role="status">待语义复核，暂不参与自动召回、摘要或直接晋升。</p>}
        {tab === 'body' && (r.body == null ? <Message text="正文不可用" /> : r.body === '' ? <Message text="正文为空" /> : raw ? <pre className="r2-raw">{r.body}</pre> : <MemoryMarkdown text={r.body} />)}
        {tab === 'body' && (layer === 'topic' || layer === 'episodic') &&
          <Connections scope={scope} row={r} topic={layer === 'topic'} />}
        {tab === 'edit' && writable && (
          <div className="r2-edit git-tag-field">
            <textarea aria-label="编辑正文" value={draft} disabled={busy} onChange={e => edit(e.target.value)} />
            <div className="r2-edit-actions">
              <button type="button" className="ghost-btn" disabled={busy} onClick={() => { edit(r.body ?? ''); show('body'); }}>取消</button>
              <button type="button" className="primary-btn" disabled={busy || !!failure || !draft.trim() || draft === r.body} onClick={() => void save()}>
                {busy ? '正在保存…' : '保存为新版本'}
              </button>
            </div>
          </div>
        )}
        {related && (!Array.isArray(data?.items) || typeof data.total !== 'number' ? (
          <Message error={error || (data ? '详情响应格式不支持' : '')} retry={() => reload(n => n + 1)} />
        ) : (
          <div className="r2-related">
            {!data.items.length && <Message text="没有可见记录" />}
            {data.items.map((v, i) => (
              <section className="r2-related-item" key={v.historyId || v.id || [v.sourceId, v.targetId, v.kind, i].join(':')}>
                {tab === 'history' ? (
                  <>
                    <div className="r2-related-head">
                      <small>{v.current ? '当前 · ' : ''}{v.historyId}　{time(v)}</small>
                      {writable && !v.current && v.historyId && <button type="button" className={restore === v.historyId ? 'primary-btn' : 'ghost-btn'}
                        disabled={busy || !!failure}
                        onClick={() => { if (restore === v.historyId) void save(); else confirm(v.historyId!); }}>
                        {busy && restore === v.historyId ? '正在恢复…' : restore === v.historyId ? '确认恢复为新版本' : '恢复此版本'}
                      </button>}
                      {restore === v.historyId && <button type="button" className="ghost-btn" disabled={busy} onClick={() => confirm('')}>取消</button>}
                    </div>
                    {v.body == null ? <Message text="该版本正文不可见" /> : <MemoryMarkdown text={v.body} />}
                  </>
                ) : (
                  <div className="r2-relation-entry"><span className="mono">{v.sourceId} → {v.targetId}</span><small>{[v.kind, v.stance, (v.sourceArchived || v.targetArchived) && '含归档'].filter(Boolean).join(' · ')}</small></div>
                )}
              </section>
            ))}
            <Pager offset={offset} total={data.total} move={n => { confirm(''); move(n); }} />
          </div>
        ))}
        {failure && <Message error={failure} />}
      </div>
    </article>
  );
}

function Connections({ scope, row, topic }: { scope: Scope; row: Row; topic: boolean }) {
  const [open, toggle] = useState(false);
  const [epoch, reload] = useState(0);
  const { data, error } = useRead<Page>(open ? (topic ? 'topicEvents' : 'evidence') : '', { ...scope, id: row.id }, epoch);
  return (
    <section className="r2-connections">
      <button type="button" className="ghost-btn" aria-expanded={open} onClick={() => toggle(!open)}>
        <Link2 size={14} />{topic ? '主题事件' : '原话依据'}<ChevronDown size={13} />
      </button>
      {open && (!Array.isArray(data?.items) ? (
        <Message error={error || (data ? '关联响应格式不支持' : '')} retry={() => reload(n => n + 1)} />
      ) : !data.items.length ? (
        <Message text="没有可见关联" />
      ) : data.items.map(x => (
        <div className="r2-related-item" key={x.id}>
          <small className="mono">{x.id}</small>
          {x.title ? <p>{x.title}</p> : x.body ? <MemoryMarkdown text={x.body} /> : <p>{[originLabel(x.origin), x.captureMode, statusLabel(x.sourceStatus)].filter(Boolean).join(' · ') || '内容不可用'}</p>}
        </div>
      )))}
    </section>
  );
}

type MaintenanceKind = 'extract' | 'draft_fallback' | 'consolidate' | 'review';
type MaintainBucket = {
  member: string; workspace: string; readyTasks: string[];
  pendingExtractEntries?: number; pendingExtractSessions?: number; pendingFallbackDrafts?: number;
  pendingConsolidateCandidates?: number; pendingReviewNewItems?: number; pendingReviewStaleItems?: number;
};
type MaintainHold = {
  batchId: string; member: string; workspace: string; taskKind: string;
  reason: string; evidenceRefs: string; pendingItems: number; heldAtMs: number;
};
type Candidate = { id: string; version: number; versionId: string; itemVersion: string };
type MaintenanceReceipt={requestId:string;actor:string;member:string;workspace:string;kind:string;createdAtMs:number;itemCount:number;pendingCount:number;completedCount:number;staleCount:number};
type MaintenanceBatch={batchId:string;actor:string;member:string;workspace:string;kind:string;status:string;decision:string;reason:string;itemCount:number;startedAtMs:number;finishedAtMs?:number};
type MaintenancePolicy={editable:false;pollIntervalMs:number;leaseTtlMs:number;extractMinEntries:number;extractMinSessions:number;extractMaxAgeMs:number;extractBatchMaxEntries:number;consolidateMinCandidates:number;consolidateMaxAgeMs:number;consolidateBatchMaxEntries:number;reviewMinNewItems:number;reviewMaxAgeMs:number;reviewBatchMaxEntries:number};
const taskNames: Record<MaintenanceKind, string> = { extract:'提取', draft_fallback:'草稿补录', consolidate:'整合', review:'复核' };
const candidateKey = (r: Candidate) => JSON.stringify([r.id, r.version, r.versionId, r.itemVersion]);
function MaintenancePanel({ scope, member, notify }: { scope: Scope; member: string; notify: (s: string) => void }) {
  const [kind, selectKind] = useState<MaintenanceKind>('extract');
  const [epoch, refresh] = useState(0);
  const [target, setTarget] = useState<MaintainBucket | null>(null);
  const [checked, setChecked] = useState<Set<string>>(() => new Set());
  const [confirming, setConfirming] = useState(false);
  const [hold, setHold] = useState<MaintainHold | null>(null);
  const [reason, setReason] = useState('');
  const [evidence, setEvidence] = useState('');
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState('');
  const working = useRef(false), requestId = useRef(''), alive = useRef(true);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  const permitted = scope.canInspect !== false;
  const { data, error } = useRead<{ok:boolean; checkedAtMs?:number; buckets:MaintainBucket[]; holds?:MaintainHold[]; totalReadyBuckets?:number; canInspect?:boolean; canManage?:boolean; activeLease?:boolean; receipts?:MaintenanceReceipt[]; batches?:MaintenanceBatch[]; historyLimit?:number; policy?:MaintenancePolicy }>(
    permitted ? 'maintenance' : '', { ...scope, kind }, epoch);
  const manageable = data?.ok === true && data.canManage === true;
  const canQueue = manageable && (kind === 'consolidate' || kind === 'review');
  const { data: candidates, error: candidateError } = useRead<{ok:boolean;kind:MaintenanceKind;member:string;workspace:string;hasMore:boolean;items:Candidate[]}>(
    canQueue && target ? 'maintenanceCandidates' : '', { ...scope, kind, member: target?.member, workspace: target?.workspace }, epoch);
  useEffect(() => {
    if (!permitted || target || hold || busy) return;
    const timer=window.setInterval(() => { if (!working.current) refresh(n=>n+1); }, 15000);
    return ()=>window.clearInterval(timer);
  },[permitted,target,hold,busy]);
  const matching = target && candidates?.ok === true && candidates.kind === kind &&
    candidates.member === target.member && candidates.workspace === target.workspace && Array.isArray(candidates.items) &&
    candidates.items.every(c => typeof c.id === 'string' && Number.isInteger(c.version) && typeof c.versionId === 'string' && typeof c.itemVersion === 'string' && c.itemVersion.length > 0);
  const selected = matching ? candidates!.items.filter(c => checked.has(candidateKey(c))) : [];
  function reset() {
    setTarget(null); setChecked(new Set()); setConfirming(false); setHold(null); setReason(''); setEvidence(''); setFailure(''); requestId.current = '';
  }
  function reload() { reset(); refresh(n => n + 1); }
  function choose(bucket: MaintainBucket) { reset(); setTarget(bucket); }
  function changeSelection(values: Set<string>) {
    setChecked(values); setConfirming(false); setFailure(''); requestId.current = '';
  }
  async function enqueue() {
    if (!canQueue || !target || !matching || !selected.length || !confirming || working.current) return;
    working.current = true; setBusy(true); setFailure('');
    requestId.current ||= crypto.randomUUID();
    try {
      const result = await call<{ok?:boolean;requestId?:string;itemCount?:number;pendingCount?:number;automaticStarted?:boolean}>('maintenanceEnqueue', {
        ...scope, kind, member: target.member, workspace: target.workspace, requestId: requestId.current, candidates: selected,
      });
      if (!alive.current) return;
      if (result?.ok !== true || result.requestId !== ("desktop:" + requestId.current) || result.automaticStarted !== false || result.itemCount !== selected.length)
        throw Error('回执格式不符，请刷新核对队列，不要自动重试');
      notify('已登记 ' + result.itemCount + ' 条维护任务，未自动启动维护'); reload();
    } catch (e) { if (alive.current) setFailure(String(e) + ' · 请刷新核对后再决定。'); }
    finally { working.current = false; if (alive.current) setBusy(false); }
  }
  async function resume() {
    const refs = evidence.split(/\n/).map(s => s.trim()).filter(Boolean);
    if (!manageable || !hold || !reason.trim() || !refs.length || !confirming || working.current) return;
    working.current = true; setBusy(true); setFailure('');
    try {
      const result = await call<{ok?:boolean;resumedItems?:number;automaticStarted?:boolean}>('maintenanceResume', {
        ...scope, batchId: hold.batchId, member: hold.member, workspace: hold.workspace, taskKind: hold.taskKind, reason: reason.trim(), evidenceRefs: refs,
      });
      if (!alive.current) return;
      if (result?.ok !== true || result.automaticStarted !== false || !Number.isInteger(result.resumedItems))
        throw Error('回执格式不符，请刷新核对暂停批次，不要自动重试');
      notify('已续接 ' + result.resumedItems + ' 条暂停项目，未自动启动维护'); reload();
    } catch (e) { if (alive.current) setFailure(String(e) + ' · 请刷新核对后再决定。'); }
    finally { working.current = false; if (alive.current) setBusy(false); }
  }
  if (!permitted) return <section className="r2-maint"><h3>维护待办</h3><p>当前以 {member} 的普通成员身份浏览。提取、整合和复核任务需要单独的维护授权。</p></section>;
  return (
    <section className="r2-maint">
      <div className="r2-maint-toolbar">
        <h3>维护待办</h3>
        <UcGlassSelect ariaLabel="维护任务类型" disabled={busy} value={kind}
          onChange={k => { if (!working.current) { reset(); selectKind(k); } }}
          options={Object.entries(taskNames).map(([value,label])=>({value:value as MaintenanceKind,label}))}/>
        <button type="button" className="icon-btn" title="重新读取" aria-label="重新读取" disabled={busy} onClick={reload}><RefreshCw size={15}/></button>
      </div>
      {!Array.isArray(data?.buckets) || data.ok !== true ? (
        <Message error={error || (data ? '维护响应格式不支持' : '')} retry={reload}/>
      ) : <>
        <p>{typeof data.totalReadyBuckets === 'number' ? data.totalReadyBuckets + ' 个工作区有就绪任务' : '维护状态已读取'}{!manageable && ' · 当前仅可查看'}</p>
        {!data.buckets.length ? <Message text="没有维护待办"/> :
          <div className="r2-maint-list">{data.buckets.map(b => (
            <div className="glass-card-hover r2-maint-card" key={JSON.stringify([b.member,b.workspace])}>
              <strong>{b.member === 'shared' ? '共享' : b.member || '成员未知'}</strong><small>{b.workspace || '全局'}</small>
              <span>{b.readyTasks?.map(t => taskNames[t as MaintenanceKind] ?? t).join('、') || '暂无就绪任务'}</span>
              <small>{[
                b.pendingExtractEntries != null && '待提取 ' + b.pendingExtractEntries,
                b.pendingExtractSessions != null && '会话 ' + b.pendingExtractSessions,
                b.pendingFallbackDrafts != null && '待补录 ' + b.pendingFallbackDrafts,
                b.pendingConsolidateCandidates != null && '待整合 ' + b.pendingConsolidateCandidates,
                b.pendingReviewNewItems != null && '新复核 ' + b.pendingReviewNewItems,
                b.pendingReviewStaleItems != null && '需重审 ' + b.pendingReviewStaleItems,
              ].filter(Boolean).join(' · ')}</small>
              {canQueue && <button type="button" className="ghost-btn" disabled={busy}
                onClick={() => choose(b)}>查看并选择{taskNames[kind]}条目</button>}
            </div>
          ))}</div>}
        <section className="r2-related-item">
          <h3>维护运行状态</h3>
          <p>{typeof data.activeLease === 'boolean' ? (data.activeLease ? '执行租约有效（维护执行中）' : '当前没有执行租约') : '执行状态未返回'}{data.checkedAtMs ? ' · ' + new Date(data.checkedAtMs).toLocaleTimeString('zh-CN',{hour12:false}) : ''}</p>
          <details>
            <summary>当前维护规则（只读）</summary>
            {data.policy ? <div className="r2-maint-card">
              <small>提取：{data.policy.extractMinEntries} 条 / {data.policy.extractMinSessions} 会话 / 最久 {data.policy.extractMaxAgeMs/3600000} 小时 · 每批最多 {data.policy.extractBatchMaxEntries} 条</small>
              <small>整合：{data.policy.consolidateMinCandidates} 条 / 最久 {data.policy.consolidateMaxAgeMs/86400000} 天 · 每批最多 {data.policy.consolidateBatchMaxEntries} 条</small>
              <small>复查：{data.policy.reviewMinNewItems} 条 / 最久 {data.policy.reviewMaxAgeMs/86400000} 天 · 每批最多 {data.policy.reviewBatchMaxEntries} 条</small>
              <small>轮询间隔 {data.policy.pollIntervalMs/60000} 分钟 · 执行租约 {data.policy.leaseTtlMs/60000} 分钟；不是自动维护开启状态。</small>
            </div>:<Message text="后端未返回当前规则"/>}
          </details>
        </section>
        <section className="r2-related-item">
          <h3>已登记请求（最近 {data.historyLimit ?? '若干'} 条）</h3>
          {Array.isArray(data.receipts) ? data.receipts.length ? data.receipts.map(r=><div className="glass-card-hover r2-maint-card" key={r.requestId}>
            <strong>{taskNames[r.kind as MaintenanceKind] || r.kind} · {r.itemCount} 项</strong>
            <small>{r.member} · {r.workspace} · {new Date(r.createdAtMs).toLocaleString('zh-CN',{hour12:false})}</small>
            <small>待执行 {r.pendingCount} · 已处理 {r.completedCount} · 版本失效/不可用 {r.staleCount}</small>
            <small className="mono">{r.requestId}</small>
          </div>):<Message text="暂无已登记任务"/>:<Message text="后端未返回登记记录"/>}
        </section>
        <section className="r2-related-item">
          <h3>执行批次（最近 {data.historyLimit ?? '若干'} 条）</h3>
          {Array.isArray(data.batches) ? data.batches.length ? data.batches.map(b=><div className="glass-card-hover r2-maint-card" key={b.batchId}>
            <strong>{taskNames[b.kind as MaintenanceKind] || b.kind} · {b.decision==='conflict_hold'?'冲突暂停':(({running:'执行中',completed:'已完成',failed:'失败'} as Record<string,string>)[b.status] ?? b.status)} · {b.itemCount} 项</strong>
            <small>{b.member} · {b.workspace} · {new Date(b.startedAtMs).toLocaleString('zh-CN',{hour12:false})}</small>
            {b.reason && <span>{b.reason}</span>}
            {b.finishedAtMs && <small>结束 {new Date(b.finishedAtMs).toLocaleString('zh-CN',{hour12:false})}</small>}
          </div>):<Message text="暂无执行批次"/>:<Message text="后端未返回批次记录"/>}
        </section>
        {target && <section className="r2-related-item">
          <div className="r2-maint-toolbar"><h3>{taskNames[kind]}候选</h3><button type="button" className="ghost-btn" disabled={busy} onClick={reset}>关闭</button></div>
          <small>{target.member} · {target.workspace || '全局'}</small>
          {!matching ? <Message error={candidateError || (candidates ? '候选响应与当前选择不匹配' : '')} retry={() => refresh(n=>n+1)}/> :
            candidates!.items.length ? <>
              {candidates!.hasMore && <p>仅展示本批固定候选，仍有其他候选；不会自动选择或入队其余记录。</p>}
              <div className="r2-maint-actions">
                <button type="button" className="ghost-btn" disabled={busy} onClick={() => changeSelection(new Set(candidates!.items.map(candidateKey)))}>选择本批全部</button>
                <button type="button" className="ghost-btn" disabled={busy} onClick={() => changeSelection(new Set())}>清空</button>
              </div>
              <div className="r2-maint-candidates">{candidates!.items.map(c => {
                const k=candidateKey(c), active=checked.has(k);
                return <button key={k} type="button" className={'ghost-btn' + (active ? ' active' : '')} aria-pressed={active}
                  disabled={busy} onClick={() => { const next=new Set(checked); if(active)next.delete(k); else next.add(k); changeSelection(next); }}>
                  <span className="mono">{c.id}</span><small>v{c.version} · {c.versionId}{active ? ' · 已选' : ''}</small>
                </button>;
              })}</div>
              <div className="r2-maint-actions">
                <button type="button" className="primary-btn" disabled={busy || !selected.length || !!failure}
                  onClick={() => confirming ? void enqueue() : setConfirming(true)}>
                  {confirming ? '确认登记 ' : '登记 '} {selected.length} 条{taskNames[kind]}任务
                </button>
                {confirming && <button type="button" className="ghost-btn" disabled={busy} onClick={() => setConfirming(false)}>取消</button>}
              </div>
              <p>只登记当前所选版本的维护任务，不立即运行或授予维护权限。</p>
            </> : <Message text="当前没有可登记候选"/>}
        </section>}
        <section className="r2-related-item">
          <h3>暂停批次</h3>
          {Array.isArray(data.holds) ? data.holds.length ? data.holds.map(h => (
            <div className="glass-card-hover r2-maint-card" key={h.batchId}>
              <strong>{taskNames[h.taskKind as MaintenanceKind] || h.taskKind} · {h.pendingItems} 条</strong>
              <small>{h.member} · {h.workspace || '全局'} · {h.batchId}</small>
              <span>{h.reason || '没有可见暂停原因'}</span>
              {manageable && <button type="button" className="ghost-btn" disabled={busy} onClick={() => { reset(); setHold(h); }}>查看并续接</button>}
            </div>
          )) : <Message text="没有暂停批次"/> : <Message text="暂停批次状态不可用"/>}
          {hold && <div className="r2-maint-card git-tag-field">
            <strong>续接 {hold.batchId}</strong><small>{hold.member} · {hold.workspace || '全局'}</small>
            <label>续接原因<textarea aria-label="续接原因" value={reason} disabled={busy} onChange={e => { setReason(e.target.value); setConfirming(false); }}/></label>
            <label>已核验证据引用（每行一项）<textarea aria-label="已核验证据引用" value={evidence} disabled={busy} onChange={e => { setEvidence(e.target.value); setConfirming(false); }}/></label>
            <div className="r2-maint-actions">
              <button type="button" className="ghost-btn" disabled={busy} onClick={reset}>取消</button>
              <button type="button" className="primary-btn" disabled={busy || !reason.trim() || !evidence.trim() || !!failure}
                onClick={() => confirming ? void resume() : setConfirming(true)}>{confirming ? '确认续接暂停批次' : '续接暂停批次'}</button>
            </div>
            <p>仅恢复指定批次，不立即运行维护。</p>
          </div>}
        </section>
        {failure && <Message error={failure} retry={reload}/>}
      </>}
    </section>
  );
}
const layerIcons = { short_term: Clock3, long_term: BookOpen, permanent: Anchor, episodic: FileText, event: Link2, topic: Tags, transcript: MessageSquare, handover: ClipboardList, maintenance: Settings2 };
export function DatabaseContents({ scope, member, notify }: {
  scope: Scope; member: string; notify: (s: string) => void; refresh?: () => void;
}) {
  const [layer, select] = useState<Layer>('long_term');
  const [refreshEpoch, refreshView] = useState(0);
  return (
    <div className="r2-layout">
      <nav className="r2-categories" aria-label="记忆分类">
        <div className="r2-category-picker"><UcGlassSelect ariaLabel="选择记忆分类" value={layer} onChange={select} options={(Object.keys(layers) as Layer[]).filter(l => l !== 'maintenance').map(value=>({value,label:layers[value]}))}/></div>
        <div className="r2-category-buttons">
        {(Object.keys(layers) as Layer[]).filter(l => l !== 'maintenance').map(l => {
          const Icon = layerIcons[l];
          return <button type="button" key={l} className={'segmented-btn' + (layer === l ? ' active' : '')} aria-pressed={layer === l}
            onClick={() => select(l)}><Icon size={15} aria-hidden /><span>{layers[l]}</span></button>;
        })}
        </div>
        <button type="button" className="icon-btn r2-global-refresh" aria-label="刷新数据库" title="刷新当前分类" onClick={() => refreshView(n=>n+1)}><RefreshCw size={15} /></button>
      </nav>
      <Browser key={JSON.stringify([scope.profile, scope.selector, scope.workspace, layer])} scope={scope} member={member} layer={layer} notify={notify} refreshEpoch={refreshEpoch} />
    </div>
  );
}


