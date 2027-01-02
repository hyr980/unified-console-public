import { projectionScale } from '../../components/graphProjection';
import { useEffect, useMemo, useRef, useState } from 'react';
import { POOL_KINDS } from './memoryHelpers';
import { call, time, type Scope, type Row, type Space } from './R2Data';
import { MemoryOverviewCache } from './memoryOverviewCache';
import type {
  GraphMemoryNode,
  GraphMemoryEdge,
  OfficeMember,
  PermanentMemo,
  PoolMemoryItem,
  HandoverItem,
  EventAnchorItem,
  EpisodicItem,
} from '../../api/types';

type Point = { id: string; xyz: number[]; links: { id: string; weight: number }[] };
export function project(rows: Row[], points: Point[] = []) {
  const index = new Map(rows.map((r, i) => [r.id, i + 1]));
  const byId = new Map(points.map((p) => [p.id, p]));
  const scale = projectionScale(points);
  const graphEdges: GraphMemoryEdge[] = [];
  const missing = rows.filter((r) => !byId.has(r.id)).length;
  let slot = 0;
  const graphNodes: GraphMemoryNode[] = rows.map((r, i) => {
    const point = byId.get(r.id);
    for (const link of point?.links ?? []) {
      const dst = index.get(link.id);
      if (dst && byId.has(link.id))
        graphEdges.push({ src: i + 1, dst, kind: 'semantic', weight: link.weight });
    }
    // Unindexed records form an outer ring and never receive semantic edges.
    const angle = point ? 0 : (2 * Math.PI * slot++) / missing;
    const [x, y, z] = point
      ? point.xyz.map(v => 0.5 + v * scale)
      : [0.5 + 0.46 * Math.cos(angle), 0.5 + 0.46 * Math.sin(angle), 0.5];
    return {
      id: i + 1,
      displayId: r.id,
      member: r.member ?? '',
      workspace: r.workspace ?? r.workspaceId ?? '',
      sourceAuthor: r.sourceAuthor,
      title: r.title || r.body?.slice(0, 48) || r.id,
      category:
        !point && r.temperature !== 'cold'
          ? '长期 · 未投影'
          : r.temperature === 'cold'
            ? '长期 · 冷'
            : r.temperature === 'hot'
              ? '长期 · 热'
              : '长期 · 温度未知',
      date: time(r),
      heat: Math.round(100 * Math.min(1, Math.max(0, r.heat ?? 0))),
      tier: r.temperature === 'cold' ? 'cold' : r.temperature === 'hot' ? 'hot' : 'unknown',
      x,
      y,
      z,
      cluster: (x > 0.5 ? 1 : 0) + (y > 0.5 ? 2 : 0) + (z > 0.5 ? 4 : 0),
      markdown: r.body ?? '',
      attachments: [],
      status: r.status,
      layoutLocked: true,
    };
  });
  return { graphNodes, graphEdges, missing };
}
type Overview = { items: Row[]; permanent: Row[]; points: Point[]; skipped?: number; projectionError?: string };
const overviewCache = new MemoryOverviewCache<Overview>();
function useOverview(instanceKey: string, epoch: number) {
  const [state, set] = useState<{key:string; data?:Overview; error?:string}>({key:'',data:undefined});
  const previous = useRef({key:'',epoch});
  useEffect(() => {
    if (!instanceKey) return;
    let live = true;
    const force = previous.current.key === instanceKey && previous.current.epoch !== epoch;
    previous.current = {key:instanceKey,epoch};
    const cached=overviewCache.peek(instanceKey);
    if (cached) set({key:instanceKey,data:cached});
    overviewCache.load(instanceKey,()=>call<Overview>('overview',{}),force).then(
      data=>{ if (live) set({key:instanceKey,data}); },
      err=>{ if (live) set({key:instanceKey,data:overviewCache.peek(instanceKey),error:String(err)}); },
    );
    return () => {live=false;};
  }, [instanceKey, epoch]);
  return state.key===instanceKey ? state : {key:instanceKey,data:overviewCache.peek(instanceKey)};
}
type Data = { key: string; groups: Record<string, Row[]>; rows: Row[]; error?: string };
function useRows(scope: Scope, layers: string, epoch: number, instanceKey: string, scopeReady: boolean) {
  const key = JSON.stringify([instanceKey,scope.profile,scope.workspace,scope.globalOnly,layers]);
  const cache = useRef(new Map<string,Data>());
  const [state,set] = useState<Data>();
  const [refreshEpoch,retry] = useState(0);
  useEffect(() => {
    if (!instanceKey || !scopeReady || !scope.profile || !layers) return;
    let stale=false, inFlight=false;
    const names=layers.split(',');
    const previous=cache.current.get(key);
    if(previous)set(previous);
    const refresh=async()=>{
      if(stale||inFlight||document.hidden)return;
      inFlight=true;
      async function read(layer: string) {
        if (layer === 'handover') {
          if (scope.globalOnly) return [];
          const result=await call<{handovers:Row[]}>('handover',scope);
          if(!Array.isArray(result.handovers))throw Error('交接列表格式不支持');
          return result.handovers;
        }
        const items:Row[]=[];
        const seen=new Map<string,number>();
        let offset=0;
        while(!stale){
          const page=await call<{items:Row[];total:number}>('list',{...scope,layer,offset,bulk:true});
          if(!Array.isArray(page.items)||!Number.isInteger(page.total))throw Error('列表格式不支持');
          offset+=page.items.length;
          for(const row of page.items){
            const prevIdx=seen.get(row.id);
            if(prevIdx===undefined){
              seen.set(row.id,items.length);
              items.push(row);
            }else if((row.revision??0)>=(items[prevIdx].revision??0)){
              items[prevIdx]=row;
            }
          }
          if(offset>=page.total)break;
          if(!page.items.length)throw Error('列表分页中断，请刷新');
        }
        return items;
      }
      try{
        const results=await Promise.allSettled(names.map(read));
        if(stale)return;
        const groups={...(cache.current.get(key)?.groups??{})}, errors:string[]=[];
        results.forEach((result,i)=>{
          if(result.status==='fulfilled')groups[names[i]]=result.value;
          else errors.push(String(result.reason));
        });
        const data={key,groups,rows:names.flatMap(name=>groups[name]??[]),error:errors.length?errors.join('；'):undefined};
        cache.current.delete(key);cache.current.set(key,data);
        if(cache.current.size>8)cache.current.delete(cache.current.keys().next().value!);
        set(data);
      }finally{inFlight=false;}
    };
    void refresh();
    const onReturn=()=>{void refresh();};
    window.addEventListener('focus',onReturn);
    document.addEventListener('visibilitychange',onReturn);
    return ()=>{stale=true;window.removeEventListener('focus',onReturn);document.removeEventListener('visibilitychange',onReturn);};
  },[key,epoch,refreshEpoch,scopeReady]);
  const data=state?.key===key?state:cache.current.get(key);
  return {data,loading:!!instanceKey&&scopeReady&&!!layers&&!data,retry:()=>retry(n=>n+1)};
}
const empty: Row[] = [];
export function useLibrary(scope: Scope, view: string, members: OfficeMember[], epoch: number, instanceKey:string, scopeReady:boolean, workspaces:Space[]) {
  const layer =
    ({ pool: 'short_term', handover: 'handover', episodic: 'event,episodic' } as Record<string, string>)[view] ?? '';
  const overview = useOverview(instanceKey,epoch);
  const state = useRows(scope,layer,epoch,instanceKey,scopeReady);
  const rows=(view==='graph'?overview.data?.items:state.data?.rows)??empty;
  const graph=useMemo(()=>project(overview.data?.items??empty,overview.data?.points),[overview.data]);
  const pm = overview.data?.permanent;
  const permanentMemos = useMemo(
    () =>
      (pm ?? []).map((row, i): PermanentMemo & { row: Row } => ({
        row,
        id: i + 1,
        uid: row.id,
        owner: row.member ?? '',
        topic: row.title || row.id,
        content: row.body ?? '',
        updatedAt: time(row),
      })),
    [pm],
  );
  const adapted = useMemo(() => {
    const author = (r: Row) => r.sourceAuthor || r.member || '';
    const name = (r: Row) => members.find((m) => m.id === author(r))?.name || author(r);
    const wsKey = (r: Row) => r.workspaceId || r.workspace || '';
    const ws = (r: Row) => {
      const id=wsKey(r);
      const match=workspaces.find(w=>w.id===id||w.absPath===id||w.selector===id);
      return match?.absPath||match?.name||id||'全局';
    };
    const at = (r: Row) => r.eventTimeMs ?? r.createdAtMs ?? r.createdAt ?? 0;
    const title = (r: Row) => r.title || r.body?.split('\n')[0].slice(0, 60) || r.id;
    const poolItems: (PoolMemoryItem & {status?:string,pendingSemanticReview?:boolean,workspaceLabel?:string})[] =
      view === 'pool'
        ? rows.map((r, i) => ({
            id: i + 1,
            displayId: r.id,
            authorId: author(r),
            authorName: name(r),
            workspace: wsKey(r),
            workspaceLabel: ws(r),
            status:r.status, pendingSemanticReview:r.pendingSemanticReview,
            kind: r.pendingSemanticReview ? 'pending' : (POOL_KINDS.find((k) => k === r.kind) ?? 'unknown'),
            tier: 'dynamic',
            heat: r.heat == null ? -1 : Math.round(100 * Math.min(1, Math.max(0, r.heat))),
            hits: 0,
            time: time(r),
            ts: at(r),
            text: (r.pendingSemanticReview ? '【待复核】' : '') + (r.body ?? ''),
          }))
        : [];
    const handoverItems: (HandoverItem & {workspaceLabel?:string})[] =
      view === 'handover'
        ? rows.map((r, i) => ({
            id: i + 1,
            displayId: r.id,
            authorId: author(r),
            authorName: name(r),
            workspace: wsKey(r),
            workspaceLabel: ws(r),
            category: ws(r),
            title: title(r),
            date: time(r),
            ts: at(r),
            summary: r.body ?? '',
          }))
        : [];
    const eventAnchors: (Omit<EventAnchorItem,'status'> & {status:string,eventSummary?:string,body?:string,workspaceLabel?:string})[] = rows
      .filter((r) => r.layer === 'event')
      .map((r) => ({
        id: r.id,
        title: title(r),
        scope: r.member === 'shared' ? 'shared' : 'personal',
        ownerAgentId: r.member ?? '',
        workspaceKey: wsKey(r),
        workspaceLabel: ws(r),
        parentEventId: r.parentEventId,
        eventSummary: r.eventSummary, body: r.body,
        cues: r.cues ?? [],
        heatPct: NaN,
        lastActiveAt: 0,
        firstTs: r.eventTimeMs ?? 0,
        lastTs: 0,
        status: r.status ?? 'unknown',
        createdAt: r.eventCreatedAt ?? r.createdAt ?? 0,
        updatedAt: r.updatedAt ?? 0,
      }));
    const episodicItems: (EpisodicItem & {workspaceLabel?:string})[] = rows
      .filter((r) => r.layer === 'episodic')
      .map((r, i) => ({
        id: i + 1,
        displayId: r.id,
        ownerAgentId: r.member ?? '',
        visibility: r.member === 'shared' ? 'shared_read' : 'private_only',
        workspaceKey: wsKey(r),
        workspaceLabel: ws(r),
        title: title(r),
        body: r.body ?? '',
        cues: r.cues ?? [],
        sourceTxRefs: [],
        emotionSource: r.emotionSnapshot?.source === 'recorded' ? 'recorded' : r.emotionSnapshot?.source === 'inferred' ? 'inferred' : 'none',
        emotionSnapshot:r.emotionSnapshot,
        status: r.status ?? '',
        createdAt: r.episodeCreatedAt ?? r.createdAt ?? at(r),
        updatedAt: r.updatedAt ?? 0,
      }));
    return { poolItems, handoverItems, eventAnchors, episodicItems };
  }, [rows, view, members, workspaces]);
  return {
    ...adapted,
    ...graph,
    rows,
    permanentMemos,
    overviewError: overview.error,
    projectionError: overview.data?.projectionError,
    skipped: overview.data?.skipped ?? 0,
    loading: !overview.data && !overview.error,
    viewLoading:state.loading,viewError:state.data?.error,retryVisible:state.retry,
    error: view === 'graph' ? overview.error : state.data?.error,
  };
}
