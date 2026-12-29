import { useState, useEffect, useRef, useCallback } from 'react';
import {
  Users,
  Globe,
  LockKeyhole,
  ScanEye,
  MousePointer2,
  Send,
  FileUp,
  Trash2,
  Wallet,
  ShieldOff,
  SlidersHorizontal,
  Radio,
  Contact,
  Clapperboard,
  History,
  RefreshCw,
  Ellipsis,
  Monitor,
  Pause,
  Play,
  Power,
  UserCheck,
  X,
  Check,
  Activity,
  ChevronsDownUp,
  ChevronsUpDown,
} from 'lucide-react';
import {
  bindOwnerAccounts,
  decideCreationTask,
  decideMediaApproval,
  deleteCreationTask,
  ensureMediaService,
  fetchCreationTasks,
  fetchMediaAudit,
  fetchMediaConfig,
  fetchOwnerLabel,
  fetchP2Config,
  fetchP2Tasks,
  invokeMediaDestroy,
  invokeMediaNavigate,
  invokeMediaEnsure,
  invokeMediaStatus,
  mediaInstanceAction,
  registerMediaBridge,
  saveMediaConfig,
  saveP2Config,
  submitCreationTask,
  fetchInboundStatus, reconcileMediaReceipt, pollMediaInbox, readCreationReview, type InboundStatus,
  createCreationTask,
  type CreationTask,
  type MediaApproval,
  type MediaConfigResponse,
  type MediaPermissionPoint,
  type MediaUnsupported,
  type P2TaskRecord,
  type OwnerBindInvalidation,
  type P2View,
} from '../api/client';
import type { OfficeMember } from '../api/types';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { MediaBrowser, check, type Platform } from '../components/MediaBrowser';
import { MediaListenPanel } from '../components/MediaListenPanel';
import { Studio } from '../components/MediaStudio';
import { Policy, Fields, OriginNote, Toggle, useDraft } from '../components/MediaWorkspace';
import './media.css';

const platforms = ['bili', 'douyin'] as const;
const titles = { bili: '哔哩哔哩', douyin: '抖音' };
const tabs = ['成员权限', '互动策略', '消息与值班', '联系人', '创作与投稿', '操作记录'];
const icons = [Users, SlidersHorizontal, Radio, Contact, Clapperboard, History];
const points: Record<MediaPermissionPoint, string> = {
  public_browse: '浏览公开内容',
  private_content: '读取私人内容',
  page_control: '观察网页',
  interact: '页面互动',
  send_message: '发送私信',
  publish: '发布作品',
  delete: '删除内容',
  consume: '付费与消费',
};
const permissionIcons: Record<MediaPermissionPoint, typeof Users> = {
  public_browse: Globe,
  private_content: LockKeyhole,
  page_control: ScanEye,
  interact: MousePointer2,
  send_message: Send,
  publish: FileUp,
  delete: Trash2,
  consume: Wallet,
};
function Logo({ p }: { p: Platform }) {
  return (
    <svg viewBox="0 0 32 32" className="mw-logo" fill="none" aria-hidden>
      {p === 'bili' ? (
        <g stroke="currentColor" strokeWidth="2.7" strokeLinecap="round">
          <rect x="3" y="8" width="26" height="20" rx="6" />
          <path d="m10 3 5 5m7-5-5 5M11 16v4m10-4v4" />
        </g>
      ) : (
        ['#27e5ed', '#fa3767', 'currentColor'].map((fill, i) => (
          <path
            key={i}
            fill={fill}
            transform={['translate(-1 -1)', 'translate(1 1)', ''][i]}
            d="M16 4h5q.4 6 7 7v5q-4 0-7-2v7a8 8 0 1 1-9-8v5a3 3 0 1 0 4 3Z"
          />
        ))
      )}
    </svg>
  );
}
type Live = Record<string, { alive: boolean; url: string }>;
const isUnsupported = (r: unknown): r is MediaUnsupported => !!r && typeof r === 'object' && (r as MediaUnsupported).unsupported === true;
type QueueView = { tasks: P2TaskRecord[]; source?: string; fallback: boolean };
function readQueue(platform: Platform, result: Awaited<ReturnType<typeof fetchP2Tasks>>, config: P2View | null): QueueView | null {
  const fallback = isUnsupported(result);
  const data = fallback ? config : result;
  if (!data?.ok || !Array.isArray(data.tasks)) return null;
  return { tasks: data.tasks.filter((task) => task.platform === platform), source: data.source, fallback };
}


export function MediaPage({
  navCollapsed,
  members,
  address,
  overlayBlocked,
  onNotify,
}: {
  navCollapsed: boolean;
  members: OfficeMember[];
  address: string;
  overlayBlocked: boolean;
  onNotify: (s: string) => void;
}) {
  const [p, pick] = useState<Platform>('bili'),
    [tab, select] = useState(0),
    [menu, more] = useState<Platform>(),
    [web, view] = useState(false);
  const [queueOpen, openQueue] = useState(0);
  const [osNotice, setOsNotice] = useState(() => localStorage.getItem('uc.media.windows-notice') === '1');
  const [readThrough, markRead] = useState<Record<string,number>>({});
  const [cfg, config] = useState<MediaConfigResponse | null>(null),
    [live, status] = useState<Live>({}),
    [rules, setRules] = useState<P2View | null>(null),
    [queues, setQueues] = useState<Partial<Record<Platform, QueueView | null>>>({}),
    [audit, log] = useState<Record<string, unknown>[]>([]);
  const [inbound, setInbound] = useState<InboundStatus | null>(null);
  const [creations, setCreations] = useState<CreationTask[]>([]),
    [creationIssues, setCreationIssues] = useState<Partial<Record<Platform, MediaUnsupported>>>({});
  const [ownerLabel, setOwnerLabel] = useState('用户'),
    [ownerUnwired, setOwnerUnwired] = useState(false);
  const [busy, working] = useState(false),
    [error, fail] = useState(''),
    [selected, choose] = useState(''),
    [filter, find] = useState('');
  const epoch = useRef(0),
    mounted = useRef(false);

  const refresh = useCallback(async () => {
    const id = ++epoch.current;
    const [c, s, r, a, q, label, tasks, inbox] = await Promise.all([
      fetchMediaConfig(),
      invokeMediaStatus(),
      fetchP2Config(),
      fetchMediaAudit(100),
      Promise.all([fetchP2Tasks({ platform: 'bili', limit: 200 }), fetchP2Tasks({ platform: 'douyin', limit: 200 })]),
      fetchOwnerLabel(),
      Promise.all([fetchCreationTasks('bili'), fetchCreationTasks('douyin')]),
      fetchInboundStatus().catch(() => null),
    ]);
    if (mounted.current && id === epoch.current) {
      fail((prev) => prev.startsWith('自动刷新失败，正在重试。') ? '' : prev);
      config(c);
      status((s?.instances ?? {}) as Live);
      setRules(r);
      setInbound(inbox);
      log(a);
      setQueues({ bili: readQueue('bili', q[0], r), douyin: readQueue('douyin', q[1], r) });
      setOwnerLabel(isUnsupported(label) ? '用户' : label.label);
      setOwnerUnwired(isUnsupported(label));
      const [bili, douyin] = tasks;
      setCreations([...(isUnsupported(bili) ? [] : bili.items), ...(isUnsupported(douyin) ? [] : douyin.items)]);
      const issue = (result: typeof bili) => isUnsupported(result) ? result : !result.ok
        ? { unsupported: true as const, ok: false as const, code: 'creation-read-failed', error: '投稿记录读取失败，请检查存储后重试' }
        : undefined;
      setCreationIssues({ bili: issue(bili), douyin: issue(douyin) });
      if (c?.desktopRegistered === false) void registerMediaBridge();
    }
    return c;
  }, []);

  const run = async (job: () => Promise<void>) => {
    if (busy) return;
    working(true);
    fail('');
    try {
      await job();
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e));
    } finally {
      try {
        await refresh();
      } catch (e) {
        if (mounted.current) fail((prev) => prev || `刷新失败，操作结果请核对。${String(e)}`);
      } finally {
        working(false);
      }
    }
  };
  useEffect(() => {
    let stop = false,
      timer = 0;
    mounted.current = true;
    async function init() {
      await ensureMediaService();
      if (stop) return;
      await registerMediaBridge();
      if (stop) return;
      const c = await refresh();
      for (const k of platforms) {
        if (!stop && c?.platforms[k].enabled) {
          const ensured = check(await invokeMediaEnsure(k)) as { ok?: boolean; instance?: { url?: string } };
          const curUrl = ensured.instance?.url || '';
          if (!curUrl || curUrl === 'about:blank') {
            const home = k === 'bili' ? 'https://www.bilibili.com/' : 'https://www.douyin.com/user/self';
            check(await invokeMediaNavigate(k, home));
          }
        }
      }
    }
    async function poll() {
      if (stop) return;
      try {
        await refresh();
      } catch (e) {
        if (!stop) fail((prev) => prev || `自动刷新失败，正在重试。${String(e)}`);
      } finally {
        if (!stop) timer = window.setTimeout(poll, 4000);
      }
    }
    void init()
      .catch((e) => {
        if (!stop) fail(String(e));
      })
      .finally(() => void poll());
    return () => {
      stop = true;
      mounted.current = false;
      window.clearTimeout(timer);
    };
  }, [refresh]);

  const pc = cfg?.platforms[p],
    inst = cfg?.instances?.[p];
  const interaction = (pc?.interaction ?? {}) as Record<string, boolean | number | string | null>;
  const savedInteraction: Record<string, string | number | boolean> = {};
  for (const [k, v] of Object.entries(interaction)) if (v !== null) savedInteraction[k] = v;
  const draft = useDraft(p, savedInteraction, async (patch) => {
    try {
      const interactionPatch = { ...patch };
      if ('commentEnabled' in patch) interactionPatch['interaction/commentEnabled'] = null;
      await patchCfg(p, { interactionPatch });
      await refresh();
      onNotify('互动策略已保存');
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e));
    }
  });
  const alive = (k: Platform) => !!(live[k]?.alive ?? cfg?.instances?.[k]?.alive);
  const patchCfg = async (k: Platform, data: Record<string, unknown>) =>
    check(await saveMediaConfig({ platforms: { [k]: data } }));
  const save = (data: Record<string, unknown>) =>
    run(async () => {
      await patchCfg(p, data);
      onNotify('配置已保存');
    });
  const pause = (k: Platform) =>
    run(async () => {
      await patchCfg(k, { paused: !cfg?.platforms[k].paused });
    });
  const open = (k: Platform, creator = false) =>
    void run(async () => {
      const ensured = check(await invokeMediaEnsure(k)) as { ok?: boolean; instance?: { url?: string } };
      if (!cfg?.platforms[k].enabled) await patchCfg(k, { enabled: true });
      if (mounted.current) {
        const current = ensured.instance?.url || live[k]?.url || cfg?.instances?.[k]?.url || '';
        if (creator) {
          const target =
            k === 'bili'
              ? 'https://member.bilibili.com/platform/home'
              : 'https://creator.douyin.com/creator-micro/content/upload';
          if (!current.startsWith(new URL(target).origin + '/')) check(await invokeMediaNavigate(k, target));
        } else if (!current || current === 'about:blank') {
          const home = k === 'bili' ? 'https://www.bilibili.com/' : 'https://www.douyin.com/user/self';
          check(await invokeMediaNavigate(k, home));
        }
        pick(k);
        more(undefined);
        view(true);
      }
    });
  const name = (id?: string | null) => members.find((m) => m.id === id)?.name || id || '未指定';
  const ghosts = [
    ...new Set([...Object.keys(pc?.members ?? {}), ...(pc?.dutyMember ? [pc.dutyMember] : [])]),
  ].filter((id) => !members.some((m) => m.id === id));
  const rows = [
    ...members,
    ...ghosts.map((id) => ({ id, name: id + ' · 已失效', short: '—', online: false }) as OfficeMember),
  ];
  const mid = rows.find((m) => m.id === selected)?.id ?? rows[0]?.id;
  const pending: MediaApproval[] =
    cfg?.approvals?.filter((a) => a.status === 'pending' && a.platform === p) ?? [];
  const logs = audit
    .filter(
      (a) =>
        a.platform === p && [a.member, a.action, a.code].join(' ').toLowerCase().includes(filter.toLowerCase()),
    )
    .reverse();
  function duty(id: string | null) {
    save({ dutyMember: id });
  }
  const panel = rules?.platforms?.[p];
  const queue = queues[p];
  const readKey = 'uc.media.read.' + p;
  const seenAt = readThrough[p] ?? Number(localStorage.getItem(readKey) || 0);
  const unread = (queue?.tasks ?? []).filter(t => t.updatedMs > seenAt && ['queued','woken','unknown'].includes(t.state));
  const ownerUids = pc?.ownerUids ?? (pc?.ownerUid ? [pc.ownerUid] : []);
  const [query, searchMembers] = useState('');
  const [compact, fold] = useState(false);
  const [confirm, setConfirm] = useState('');
  const creationTasks = creations.filter((t) => t.platform === p);
  const [lastOrigin, setLastOrigin] = useState<Record<string, unknown>>();
  const creationAction = async (job: () => Promise<void>) => {
    let saved = false;
    try {
      await run(async () => {
        await job();
        saved = true;
      });
    } catch (e) {
      fail(e instanceof Error ? e.message : String(e));
    }
    return saved;
  };
  return (
    <main
      className="mw"
      style={{ left: navCollapsed ? 96 : 244 }}
      onKeyDown={(e) => {
        if (e.key === 'Escape') {
          more(undefined);
          setConfirm('');
        }
      }}
    >
      {error && (
        <div role="alert" className="mw-bar mw-error">
          <span className="mw-grow">{error}</span>
          <button title="关闭提示" onClick={() => fail('')}>
            <X />
          </button>
        </div>
      )}
      {web ? (
        <MediaBrowser
          key={p}
          p={p}
          url={live[p]?.url || inst?.url || ''}
          blocked={overlayBlocked}
          busy={busy}
          alive={alive(p)}
          human={inst?.operator === 'human'}
          paused={!!pc?.paused}
          close={() => view(false)}
          pause={() => pause(p)}
          open={open}
          run={run}
        />
      ) : (
        <>
          <div className="mw-bar glass-island enter-top">
            <Monitor />
            <strong>媒体账号</strong>
            <button
              title={compact ? '展开账号卡' : '收起账号卡'}
              aria-expanded={!compact}
              onClick={() => {
                fold(!compact);
                more(undefined);
                setConfirm('');
              }}
            >
              {compact ? <ChevronsUpDown /> : <ChevronsDownUp />}
            </button>
            {compact && (
              <div className="mw-seg">
                {platforms.map((k) => (
                  <button
                    key={k}
                    aria-pressed={p === k}
                    onClick={() => {
                      pick(k);
                      setConfirm('');
                    }}
                  >
                    {titles[k]}
                  </button>
                ))}
              </div>
            )}
            <span className="mw-grow" />
            {unread.length > 0 && <button onClick={() => { select(2); openQueue(n=>n+1); }}>未读任务 {unread.length}</button>}
            {pending.length > 0 && <button onClick={() => select(5)}>待审批 {pending.length}</button>}
            <span className="mw-status">
              <i data-on={!!cfg} />
              {cfg ? '服务在线' : '等待服务'}
            </span>
            <button
              title="刷新"
              disabled={busy}
              onClick={() =>
                run(async () => {
                  check(await ensureMediaService());
                  await registerMediaBridge();
                })
              }
            >
              <RefreshCw />
            </button>
          </div>
          <div hidden={compact} className="mw-cards enter-pop">
            {platforms.map((k) => {
              const c = cfg?.platforms[k],
                info = cfg?.instances?.[k],
                human = info?.operator === 'human',
                active = alive(k);
              const watch = rules?.platforms?.[k]?.watch;
              const dutyId = c?.dutyMember;
              return (
                <section key={k} data-platform={k} className="glass-island mw-account" data-selected={p === k}>
                  <button
                    className="mw-select"
                    aria-label={'选择' + titles[k]}
                    aria-pressed={p === k}
                    onClick={() => {
                      pick(k);
                      more(undefined);
                      setConfirm('');
                    }}
                  />
                  <div className="mw-line">
                    <div className="mw-mark">
                      <Logo p={k} />
                    </div>
                    <div className="mw-grow">
                      <h2>{titles[k]}</h2>
                      <span>{info?.account || (!active ? '未连接' : '待识别账号')}</span>
                    </div>
                    <span className="mw-status">
                      <i data-on={active && !!info?.accountConfirmed} />
                      {!c?.enabled ? '未启用' : !active ? '未启动' : info?.accountConfirmed ? '已连接' : '待确认'}
                    </span>
                    <button
                      className="mw-more"
                      title={titles[k] + '更多操作'}
                      aria-expanded={menu === k}
                      onClick={() => {
                        more(menu === k ? undefined : k);
                        setConfirm('');
                      }}
                    >
                      <Ellipsis />
                    </button>
                  </div>
                  {menu === k ? (
                    <div className="mw-actions">
                      {confirm === k ? (
                        <>
                          <strong>关闭模块并保留登录？</strong>
                          <button onClick={() => setConfirm('')}>取消</button>
                          <button
                            disabled={busy}
                            onClick={() =>
                              run(async () => {
                                await patchCfg(k, { enabled: false });
                                await invokeMediaDestroy(k);
                                more(undefined);
                              })
                            }
                          >
                            确认关闭
                          </button>
                        </>
                      ) : (
                        <>
                          <button
                            disabled={!active || busy}
                            onClick={() =>
                              run(async () => {
                                check(await mediaInstanceAction(k, human ? 'give_back' : 'takeover'));
                                more(undefined);
                              })
                            }
                          >
                            {human ? '归还控制' : '接管'}
                          </button>
                          <button
                            disabled={!c?.enabled || busy || human}
                            onClick={() =>
                              run(async () => {
                                if (active) await invokeMediaDestroy(k);
                                else check(await invokeMediaEnsure(k));
                                more(undefined);
                              })
                            }
                          >
                            {active ? '停止实例' : '启动实例'}
                          </button>
                          <button disabled={!c?.enabled || busy || human} onClick={() => setConfirm(k)}>
                            <Power />
                            关闭模块
                          </button>
                        </>
                      )}
                    </div>
                  ) : (
                    <div className="mw-facts">
                      {[
                        ['值班', name(dutyId)],
                        [
                          '操作人',
                          human
                            ? address
                            : info?.operator && info.operator !== 'none'
                              ? name(info.operator)
                              : '空闲',
                        ],
                        [
                          '监听规则',
                          c?.paused ? '已暂停' : watch && Object.values(watch).some(Boolean) ? '已配置' : '未开启',
                        ],
                        [
                          '待审批',
                          String(
                            cfg?.approvals?.filter((a) => a.platform === k && a.status === 'pending').length ?? 0,
                          ),
                        ],
                      ].map(([l, v]) => (
                        <div key={l}>
                          <span>{l}</span>
                          <b title={v}>{v}</b>
                        </div>
                      ))}
                    </div>
                  )}
                  <div className="mw-line mw-buttons">
                    <button className="mw-primary" disabled={busy || !cfg} onClick={() => open(k)}>
                      <Monitor />
                      {c?.enabled ? '打开浏览器' : '启用并打开'}
                    </button>
                    <button disabled={!c?.enabled || busy} onClick={() => pause(k)}>
                      {c?.paused ? <Play /> : <Pause />}
                      {c?.paused ? '恢复' : '暂停'}
                    </button>
                  </div>
                </section>
              );
            })}
          </div>
          <section className="mw-work glass-island enter-pop" onClick={() => more(undefined)}>
            <div className="mw-tabs">
              {tabs.map((t, i) => {
                const Icon = icons[i];
                return (
                  <button
                    key={t}
                    aria-pressed={tab === i}
                    onClick={() => {
                      select(i);
                      setConfirm('');
                    }}
                  >
                    <Icon />
                    {t}
                  </button>
                );
              })}
            </div>
            <div className="mw-body enter-swap" key={p + tab}>
              {tab === 0 && (
                <div className="mw-split">
                  <aside>
                    <div className="mw-roster-title">
                      成员 <span>{rows.length}</span>
                    </div>
                    {rows.length > 6 && (
                      <input
                        aria-label="搜索成员"
                        placeholder="搜索成员"
                        value={query}
                        onChange={(e) => searchMembers(e.target.value)}
                      />
                    )}
                    <SidebarMemberList
                      members={rows.filter(
                        (m) =>
                          rows.length <= 6 ||
                          (m.name + ' ' + m.id).toLowerCase().includes(query.trim().toLowerCase()),
                      )}
                      selectedId={mid ?? null}
                      onSelect={(id) => {
                        if (id) choose(id);
                        setConfirm('');
                      }}
                      renderTrailing={(m) =>
                        pc?.dutyMember === m.id ? (
                          <span className="mw-duty" title="值班">
                            <UserCheck size={16} />
                          </span>
                        ) : null
                      }
                    />
                  </aside>
                  <article key={mid} className="enter-swap">
                    {!mid ? (
                      <h3>暂无成员</h3>
                    ) : (
                      <>
                        <div className="mw-line">
                          <h2 className="mw-grow">
                            {name(mid)} · {titles[p]}
                          </h2>
                          <button
                            disabled={
                              !pc ||
                              busy ||
                              ((ghosts.includes(mid) || panel?.backupDuty === mid) && pc.dutyMember !== mid)
                            }
                            onClick={() => duty(pc?.dutyMember === mid ? null : mid)}
                          >
                            <UserCheck />
                            {pc?.dutyMember === mid ? '取消值班' : '设为值班'}
                          </button>
                          <button
                            className="mw-revoke"
                            disabled={busy || !pc}
                            onClick={() => {
                              if (confirm === 'revoke') {
                                save({ members: { [mid]: null } });
                                setConfirm('');
                              } else setConfirm('revoke');
                            }}
                          >
                            <ShieldOff />
                            {confirm === 'revoke' ? '确认撤销' : '全部禁止'}
                          </button>
                        </div>
                        {(Object.keys(points) as MediaPermissionPoint[]).map((key) => {
                          const Glyph = permissionIcons[key];
                          return (
                            <div key={key} className="mw-row mw-perm" role="group" aria-label={points[key]}>
                              <span>
                                <Glyph />
                                {points[key]}
                              </span>
                              <div className="mw-seg">
                                {(['deny', 'ask', 'allow'] as const).map((v, i) => (
                                  <button
                                    key={v}
                                    disabled={!pc || busy || (ghosts.includes(mid) && i !== 0)}
                                    data-rule={v}
                                    aria-pressed={(pc?.members[mid]?.[key] ?? 'deny') === v}
                                    onClick={() => save({ members: { [mid]: { permissions: { [key]: v } } } })}
                                  >
                                    {['禁止', '每次询问', '允许'][i]}
                                  </button>
                                ))}
                              </div>
                            </div>
                          );
                        })}
                        <details>
                          <summary>细分权限</summary>
                          <Fields
                            d={draft}
                            prefix={'member/' + mid}
                            names="搜索推荐 观看视频 读取字幕 截图 点击 输入 拖动 上传素材 发布作品 删除作品"
                            mode="policy"
                          />
                        </details>
                      </>
                    )}
                  </article>
                </div>
              )}
              {tab === 1 && (
                <Policy
                  d={draft}
                  members={members}
                  p={p}
                  coinEnabled={!!pc?.coinEnabled}
                  coinDailyLimit={pc?.coinDailyLimit}
                  onCoin={(enabled, dailyLimit) => save({ coinEnabled: enabled, coinDailyLimit: dailyLimit })}
                />
              )}
              {(tab === 2 || tab === 3) && (
                <div className="mw-inbox-body"><div className="mw-line">
                  <Toggle
                    label="Windows 通知（隐藏正文）"
                    value={osNotice}
                    set={(next) => {
                      localStorage.setItem('uc.media.windows-notice', next ? '1' : '0');
                      setOsNotice(next);
                    }}
                  />
                  <span className="mw-grow" />
                  <button disabled={!unread.length} onClick={()=>{
                    const latest=Math.max(...unread.map(t=>t.updatedMs));
                    localStorage.setItem(readKey,String(latest));
                    markRead(prev=>({...prev,[p]:latest}));
                  }}>标记本页已读 · {unread.length}</button>
                </div>
                <MediaListenPanel
                  queueOpen={queueOpen}
                  reconcile={(taskId,messageId)=>void run(async()=>{
                    await reconcileMediaReceipt(p,taskId,messageId);
                    onNotify('已核实送达，未重复发送');
                  })}
                  key={`${p}-${tab}`}
                  platform={p}
                  ownerUids={ownerUids}
                  ownerLabel={ownerLabel}
                  ownerUnwired={ownerUnwired}
                  bindOwner={async (ids) => {
                    let saved = false;
                    await run(async () => {
                      const r = check(await bindOwnerAccounts(p, ids)) as { invalidated: OwnerBindInvalidation };
                      saved = true;
                      onNotify(
                        `本人绑定已更新；作废旧待发 ${r.invalidated.pendingTasks}、审批 ${r.invalidated.approvals}、会话 ${r.invalidated.sessions}${r.invalidated.creationApprovals ? '、需重新审批的投稿 ' + r.invalidated.creationApprovals : ''}`,
                      );
                    });
                    return saved;
                  }}
                  contacts={tab === 3}
                  address={address}
                  members={members}
                  pc={panel}
                  tasks={queue?.tasks ?? []}
                  queueStatus={queue === undefined ? 'loading' : queue === null ? 'failed' : 'ready'}
                  inbound={inbound}
                  pollInbox={() => void run(async () => {
                    const c = await pollMediaInbox(p);
                    onNotify(`读取 ${c.records} 条，识别 ${c.events} 个事件，跳过 ${c.rejected} 条`);
                  })}
                  queueSource={queue?.source}
                  queueFallback={queue?.fallback}
                  duty={pc?.dutyMember}
                  effective={cfg?.duties?.[p]?.member}
                  changeDuty={duty}
                  d={draft}
                  busy={busy}
                  save={(data) =>
                    run(async () => {
                      check(await saveP2Config(p, data));
                      onNotify('规则已保存');
                    })
                  }
                  onOpenTask={() => open(p)}
                /></div>
              )}
              {tab === 4 && (
                <Studio
                  key={p}
                  p={p}
                  tasks={creationTasks}
                  members={members}
                  busy={busy || !cfg}
                  unwired={creationIssues[p]}
                  origin={lastOrigin}
                  open={() => open(p, true)}
                  approvals={pending.filter((a) => /publish|creation|投稿|发布/.test(a.action))}
                  review={() => select(5)}
                  create={(title, type, member) =>
                    creationAction(async () => {
                      const r = await createCreationTask({ platform: p, title, type, member: member || undefined });
                      check(r);
                      onNotify('计划已保存（未批准、未发布）');
                    })
                  }
                  approve={(id, allow) =>
                    void creationAction(async () => {
                      const r = await decideCreationTask(id, p, allow);
                      check(r);
                      onNotify(allow ? 'UC 已批准（仍未提交平台）' : '已拒绝');
                    })
                  }
                  submit={(id) =>
                    void creationAction(async () => {
                      const r = await submitCreationTask(id, p);
                      check(r);
                      setLastOrigin(r as unknown as Record<string, unknown>);
                    })
                  }
                  mode={inbound?.mode}
                  sync={(id, workId) =>
                    void creationAction(async () => {
                      const r = await readCreationReview(id, p, workId);
                      const src = inbound?.mode === 'synthetic' ? '模拟审核' : '页面审核';
                      onNotify(src + (r.advanced ? '记录已更新，请核对平台状态' : '与当前记录一致'));
                    })
                  }
                  remove={(id) =>
                    void creationAction(async () => {
                      const r = await deleteCreationTask(id, p);
                      check(r);
                    })
                  }
                />
              )}
              {tab === 5 && (
                <article>
                  <div className="mw-line">
                    <h2 className="mw-grow">操作记录 · {titles[p]}</h2>
                    <input
                      placeholder="搜索成员、操作或结果"
                      value={filter}
                      onChange={(e) => find(e.target.value)}
                    />
                  </div>
                  {pending.map((a) => (
                    <div className="mw-row" key={a.id}>
                      <div className="mw-grow">
                        <strong>{name(a.member)} · {a.summary || a.action}</strong>
                        <div className="mw-status">{a.id} · {titles[p]} · {new Date(a.createdAt).toLocaleString()} · 仅限原请求一次</div>
                      </div>
                      <div className="mw-line">
                        {[true, false].map((b) => (
                          <button
                            key={String(b)}
                            disabled={busy}
                            onClick={() =>
                              run(async () => {
                                check(await decideMediaApproval(a.id, b));
                                onNotify(b ? '已批准一次，等待成员用原请求重试，不会自动执行' : '已拒绝该请求');
                              })
                            }
                          >
                            {b ? <Check /> : <X />}
                            {b ? '允许一次' : '拒绝'}
                          </button>
                        ))}
                      </div>
                    </div>
                  ))}
                  {!logs.length && (
                    <div className="mw-empty">
                      <Activity />
                      暂无匹配记录
                    </div>
                  )}
                  {logs.map((a, i) => (
                    <details key={i}>
                      <summary>
                        {typeof a.ts === 'number' ? new Date(a.ts).toLocaleString() : ''}　{name(String(a.member))}
                        　{String(a.action)}　{a.allowed ? '允许' : '拒绝'}
                      </summary>
                      <div>{a.code === 'quota-notified' ? '已超限或仍在冷却，操作已拦截' :
                        a.code === 'quota-approval' ? '已超限，已申请一次性审批' : String(a.code ?? '')}</div>
                      <OriginNote data={a} />
                    </details>
                  ))}
                </article>
              )}
            </div>
          </section>
        </>
      )}
    </main>
  );
}
