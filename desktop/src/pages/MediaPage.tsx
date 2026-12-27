import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  decideMediaApproval,
  ensureMediaService,
  fetchMediaAudit,
  fetchMediaConfig,
  invokeMediaDestroy,
  invokeMediaEnsure,
  invokeMediaMute,
  invokeMediaNavigate,
  invokeMediaSetBounds,
  invokeMediaStatus,
  mediaInstanceAction,
  probeMediaAccount,
  registerMediaBridge,
  saveMediaConfig,
  type MediaConfigResponse,
  type MediaPermissionPoint,
  type MediaPolicy,
  type MediaPlatformConfig,
} from '../api/client';
import type { OfficeMember } from '../api/types';
import { SidebarMemberList } from '../components/SidebarMemberList';
import { MediaListenPanel } from '../components/MediaListenPanel';

interface MediaPageProps {
  navCollapsed: boolean;
  members: OfficeMember[];
  onNotify: (msg: string) => void;
}

type PlatformKey = 'bili' | 'douyin';

const PLATFORMS: Array<{ key: PlatformKey; label: string; accent: string; accountLabel: string }> = [
  { key: 'bili', label: 'B 站', accent: '#00aeec', accountLabel: 'B 站账号' },
  { key: 'douyin', label: '抖音', accent: '#fe2c55', accountLabel: '抖音账号' },
];

const PERMISSION_POINTS: Array<{ key: MediaPermissionPoint; label: string; hint: string; p1: boolean }> = [
  { key: 'public_browse', label: '公开内容浏览', hint: '账号身份、作品详情、一级评论（只读业务）', p1: true },
  { key: 'page_control', label: '页面观察', hint: '快照、截图、滚动、悬停（不改页面）', p1: true },
  { key: 'interact', label: '页面互动', hint: '点击、输入、按键、拖拽（合成页面验证）', p1: true },
  { key: 'private_content', label: '私人内容', hint: '私信/后台等敏感分区', p1: false },
  { key: 'send_message', label: '私信发送', hint: 'P2 才接入，P1 无效', p1: false },
  { key: 'publish', label: '发布', hint: 'P2+ 未接入', p1: false },
  { key: 'delete', label: '删除', hint: 'P2+ 未接入', p1: false },
  { key: 'consume', label: '消费/付费', hint: 'P2+ 未接入', p1: false },
];

const POLICY_LABEL: Record<MediaPolicy, string> = { deny: '禁止', ask: '每次询问', allow: '始终允许' };

function emptyPlatform(): MediaPlatformConfig {
  return { enabled: false, paused: false, dutyMember: null, members: {} };
}

function platformOf(cfg: MediaConfigResponse | null, p: PlatformKey): MediaPlatformConfig {
  return (cfg?.platforms?.[p] ?? emptyPlatform()) as MediaPlatformConfig;
}

/** 为「配置里存在、但当前不在 UC 成员列表」的失效成员构造占位卡（只用于显示与取消授权/取消值班，不能设为值班）。 */
function ghostMember(id: string): OfficeMember {
  return {
    id,
    name: `${id}（已失效）`,
    short: id.slice(0, 2).toUpperCase(),
    online: false,
    workspace: '',
    sessionId: '',
    mood: { valence: 0, arousal: 0, dominance: 0, label: '—' },
  };
}

function grantedPoints(pc: MediaPlatformConfig, id: string): number {
  const perms = pc.members?.[id] ?? {};
  return PERMISSION_POINTS.filter((pt) => ((perms[pt.key] as MediaPolicy | undefined) ?? 'deny') !== 'deny').length;
}

export function MediaPage({ navCollapsed, members, onNotify }: MediaPageProps) {
  const [cfg, setCfg] = useState<MediaConfigResponse | null>(null);
  const [live, setLive] = useState<Record<string, { alive: boolean; url: string; zone: string; visibleInUi?: boolean }>>({});
  const [audit, setAudit] = useState<Array<Record<string, unknown>>>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [selected, setSelected] = useState<Record<PlatformKey, string | null>>({ bili: null, douyin: null });
  const [viewing, setViewing] = useState<Record<PlatformKey, boolean>>({ bili: false, douyin: false });
  const [muted, setMuted] = useState<Record<PlatformKey, boolean>>({ bili: true, douyin: true });
  const viewRefs = useRef<Record<PlatformKey, HTMLDivElement | null>>({ bili: null, douyin: null });
  const viewingRef = useRef(viewing);
  viewingRef.current = viewing;
  const pollRef = useRef<number | null>(null);

  const refresh = useCallback(async () => {
    const [c, st, a] = await Promise.all([fetchMediaConfig(), invokeMediaStatus(), fetchMediaAudit(60)]);
    if (c) {
      setCfg(c);
      setError(null);
      // 媒体服务可能刚拉起或被巡检重拉：桌面注册丢失时补登记一次
      if (c.desktopRegistered === false) void registerMediaBridge();
    } else {
      setError('媒体服务（console-media）尚未就绪：请稍等自动拉起，或点「刷新」重试。');
    }
    if (st && typeof st === 'object') {
      const insts = ((st as Record<string, unknown>).instances ?? {}) as typeof live;
      setLive(insts);
    }
    setAudit(a);
    return c;
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      await ensureMediaService();
      if (cancelled) return;
      await registerMediaBridge();
      if (cancelled) return;
      const c = await refresh();
      // 配置里已启用的平台，重启后进入媒体页时自动拉回实例
      if (c && !cancelled) {
        for (const p of PLATFORMS) {
          if (c.platforms?.[p.key]?.enabled) await invokeMediaEnsure(p.key);
        }
        await refresh();
      }
      pollRef.current = window.setInterval(() => {
        void refresh();
      }, 3000);
    })();
    return () => {
      cancelled = true;
      if (pollRef.current) window.clearInterval(pollRef.current);
    };
  }, [refresh]);

  // 同步媒体子视图的位置/可见性（A2：只报位置，移出屏幕但不调用子 WebView hide）
  const syncBounds = useCallback(() => {
    (['bili', 'douyin'] as PlatformKey[]).forEach((p) => {
      const el = viewRefs.current[p];
      const vis = viewingRef.current[p] && !!el;
      if (!vis || !el) {
        void invokeMediaSetBounds(p, false, 0, 0, 0, 0);
        return;
      }
      const r = el.getBoundingClientRect();
      if (r.width < 24 || r.height < 24) {
        void invokeMediaSetBounds(p, false, 0, 0, 0, 0);
        return;
      }
      void invokeMediaSetBounds(p, true, Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height));
    });
  }, []);

  useEffect(() => {
    syncBounds();
    const onResize = () => syncBounds();
    window.addEventListener('resize', onResize);
    return () => window.removeEventListener('resize', onResize);
  }, [viewing, syncBounds]);

  useLayoutEffect(() => {
    syncBounds();
  });

  const patchPlatform = useCallback(
    async (p: PlatformKey, patch: Record<string, unknown>, okMsg: string) => {
      const next = await saveMediaConfig({ platforms: { [p]: patch } });
      if (next.ok === false) {
        setError(String(next.error ?? '保存被拒绝'));
        onNotify(`保存失败：${String(next.error ?? '后端拒绝')}`);
      } else {
        onNotify(okMsg);
        setError(null);
      }
      await refresh();
    },
    [onNotify, refresh],
  );

  const withBusy = useCallback(async (key: string, job: () => Promise<void>) => {
    if (busy) return;
    setBusy(key);
    try {
      await job();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  }, [busy]);

  const activeDuty = useMemo(() => cfg?.duties ?? null, [cfg]);

  /** 每个平台展示的成员卡数据：UC 办公室成员（唯一来源）+ 配置里出现但已失效的成员占位。 */
  const listFor = useCallback((p: PlatformKey): { rows: OfficeMember[]; ghostIds: Set<string> } => {
    const pc = platformOf(cfg, p);
    const inRoster = new Set(members.map((m) => m.id));
    const ghosts: OfficeMember[] = [];
    const ghostIds = new Set<string>();
    const addGhost = (id: string | null | undefined) => {
      if (!id || inRoster.has(id) || ghostIds.has(id)) return;
      ghostIds.add(id);
      ghosts.push(ghostMember(id));
    };
    addGhost(pc.dutyMember);
    Object.keys(pc.members ?? {}).forEach((id) => addGhost(id));
    return { rows: [...members, ...ghosts], ghostIds };
  }, [members, cfg]);

  const leftOffset = navCollapsed ? 96 : 244;

  return (
    <div
      style={{
        position: 'fixed',
        top: 48,
        bottom: 16,
        left: leftOffset,
        right: 16,
        overflowY: 'auto',
        padding: '6px 6px 24px',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      <div style={{ maxWidth: 1080, margin: '0 auto', display: 'grid', gap: 14 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 12, flexWrap: 'wrap' }}>
          <div style={{ fontSize: 18, fontWeight: 700, color: 'var(--text-primary)' }}>媒体账号</div>
          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
            B 站 / 抖音：每平台一个独立后台浏览器实例，成员共用账号、权限与操作记录按成员区分。只读业务（账号/详情/评论/已实测的搜索与推荐）与当前画面/字幕可用；写操作与真实收发未开放。
          </div>
          <span style={{ flex: 1 }} />
          <button className="ghost-btn" onClick={() => void withBusy('refresh', async () => { await registerMediaBridge(); await refresh(); })} disabled={!!busy}>刷新</button>
        </div>

        {error && (
          <div role="alert" style={{ padding: '8px 12px', borderRadius: 10, background: 'rgba(255, 193, 7, 0.12)', border: '1px solid rgba(255,193,7,0.35)', color: '#ffd666', fontSize: 12.5 }}>
            {error}
          </div>
        )}

        {PLATFORMS.map(({ key, label, accent, accountLabel }) => {
          const pc = platformOf(cfg, key);
          const inst = cfg?.instances?.[key];
          const liveInst = live[key];
          const duty = activeDuty?.[key];
          const alive = Boolean(liveInst?.alive ?? inst?.alive);
          const operator = inst?.operator && inst.operator !== 'none' ? inst.operator : '空闲';
          const armed = pc.enabled;
          return (
            <div key={key} style={{ borderRadius: 14, border: '1px solid var(--border-glass)', background: 'var(--surface-island, rgba(255,255,255,0.03))', padding: 14, display: 'grid', gap: 12 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                <span style={{ width: 10, height: 10, borderRadius: 99, background: armed ? accent : 'var(--text-tertiary)' }} />
                <div style={{ fontSize: 15, fontWeight: 700 }}>{label}</div>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                  {accountLabel}：{inst?.account ? `${inst.account}` : '未识别/未登录'}
                  {inst?.account ? (inst.accountConfirmed ? '（已确认）' : '（待确认）') : ''}
                </span>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>｜实例：{alive ? `运行中${liveInst?.visibleInUi ? '（展示中）' : ''}` : '未启动'}</span>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>｜当前操作人：{operator}</span>
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>｜监听：{armed ? '规则已开启（真实平台事件源未接入）' : '已关闭'}</span>
                <span style={{ flex: 1 }} />
                <button
                  className="ghost-btn"
                  disabled={!!busy}
                  onClick={() => void withBusy(`toggle-${key}`, async () => {
                    if (armed) {
                      await patchPlatform(key, { enabled: false }, `${label} 已关闭（保留登录数据）`);
                    } else if (!alive) {
                      const svc = await ensureMediaService();
                      if (!svc.ok) { setError(`${label} 无法启用：媒体服务启动失败（${svc.error ?? '未知原因'}）`); return; }
                      const r = await invokeMediaEnsure(key);
                      if (!r.ok) { setError(`${label} 实例启动失败：${r.error ?? '未知原因'}`); return; }
                      await patchPlatform(key, { enabled: true }, `${label} 已启用并启动实例`);
                    } else {
                      await patchPlatform(key, { enabled: true }, `${label} 已启用`);
                    }
                  })}
                  style={{ borderColor: armed ? 'rgba(255,255,255,0.18)' : accent }}
                >
                  {armed ? '关闭模块' : '启用模块'}
                </button>
              </div>

              <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', fontSize: 12.5 }}>
                <span style={{ color: 'var(--text-secondary)' }}>
                  值班成员：{duty?.member ? `${duty.member}` : (duty as { configured?: string } | undefined)?.configured ? `${(duty as { configured?: string }).configured}（已失效：${duty?.reason ?? ''}）` : '未指定'}
                </span>
                <span style={{ flex: 1 }} />
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy}
                  onClick={() => void withBusy(`view-${key}`, async () => {
                    const next = !viewing[key];
                    setViewing((v) => ({ ...v, [key]: next }));
                    if (next) window.requestAnimationFrame(() => syncBounds());
                  })}
                >
                  {viewing[key] ? '收起页面' : '查看页面'}
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy}
                  title={key === 'douyin' ? '抖音本人页（账号确认前先打开这个页面）' : 'B 站首页'}
                  onClick={() => void withBusy(`selfpage-${key}`, async () => {
                    const target = key === 'douyin' ? 'https://www.douyin.com/user/self' : 'https://www.bilibili.com/';
                    const r = await invokeMediaNavigate(key, target);
                    if (!r.ok) { setError(`${label} 打开页面失败：${r.error ?? '未知原因'}`); return; }
                    onNotify(`${label} 已导航到${key === 'douyin' ? '本人页' : '首页'}（请在查看页面里登录/确认）`);
                    setViewing((v) => ({ ...v, [key]: true }));
                    window.requestAnimationFrame(() => syncBounds());
                    await refresh();
                  })}
                >
                  {key === 'douyin' ? '打开本人页' : '打开首页'}
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy || operator === 'human'}
                  onClick={() => void withBusy(`take-${key}`, async () => {
                    const r = await mediaInstanceAction(key, 'takeover');
                    onNotify(r.ok ? `已接管 ${label}：AI 指令立即失效，请在页面内手动操作` : `接管失败：${r.error ?? ''}`);
                    await refresh();
                  })}
                >
                  接管
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy || operator !== 'human'}
                  onClick={() => void withBusy(`give-${key}`, async () => {
                    const r = await mediaInstanceAction(key, 'give_back');
                    onNotify(r.ok ? `已归还 ${label}：旧版本号命令全部失效，需重新确认账号` : `归还失败：${r.error ?? ''}`);
                    await refresh();
                  })}
                >
                  归还
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy || !!inst?.accountConfirmed}
                  onClick={() => void withBusy(`confirm-${key}`, async () => {
                    // 先在当前页面只读探测登录账号，再让用户确认「就是它」；探测失败就如实报原因（未登录/待验证等）
                    const pr = await probeMediaAccount(key);
                    if (!pr.ok) {
                      setError(`${label} 账号探测失败：${pr.error ?? pr.code ?? '未能从页面读到账号'}`);
                      onNotify(`${label} 账号探测失败`);
                      await refresh();
                      return;
                    }
                    const r = await mediaInstanceAction(key, 'confirm_account');
                    onNotify(r.ok ? `已确认 ${label} 当前账号 ${pr.accountId ?? ''}` : `确认失败：${r.error ?? ''}`);
                    await refresh();
                  })}
                >
                  确认当前账号
                </button>
                <button
                  className="ghost-btn"
                  disabled={!armed || !!busy}
                  onClick={() => void withBusy(`pause-${key}`, async () => {
                    await patchPlatform(key, { paused: !pc.paused }, pc.paused ? `${label} 已恢复自动化` : `${label} 已暂停自动化（保留登录与只读查看）`);
                  })}
                >
                  {pc.paused ? '恢复自动化' : '暂停自动化'}
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy}
                  onClick={() => void withBusy(`mute-${key}`, async () => {
                    const next = !muted[key];
                    const r = await invokeMediaMute(key, next);
                    if (r.ok) { setMuted((m) => ({ ...m, [key]: next })); onNotify(next ? `${label} 已静音` : `${label} 已取消静音`); }
                    else onNotify(`静音设置失败：${r.error ?? ''}`);
                  })}
                >
                  {muted[key] ? '取消静音' : '静音'}
                </button>
                <button
                  className="ghost-btn"
                  disabled={!alive || !!busy || operator === 'human'}
                  onClick={() => void withBusy(`destroy-${key}`, async () => {
                    await invokeMediaDestroy(key);
                    onNotify(`${label} 实例已关闭（保留登录数据）`);
                    await refresh();
                  })}
                >
                  停止实例
                </button>
              </div>

              {/* 媒体页面展示区：原生子视图覆盖在这里；不查看时移出屏幕（A2：不隐藏子 WebView） */}
              {viewing[key] && (
                <div
                  ref={(el) => { viewRefs.current[key] = el; }}
                  style={{ position: 'relative', width: '100%', height: 420, borderRadius: 12, overflow: 'hidden', border: '1px solid var(--border-glass)', background: '#0b0d12' }}
                >
                  {!alive && (
                    <div style={{ position: 'absolute', inset: 0, display: 'grid', placeItems: 'center', color: 'var(--text-secondary)', fontSize: 13 }}>
                      实例未运行：点「启用模块」或先启动实例
                    </div>
                  )}
                </div>
              )}
              {viewing[key] && operator === 'human' && (
                <div style={{ fontSize: 12, color: '#ffd666' }}>
                  当前为人工接管：AI 命令一律被拒绝；你可以在页面内手动操作（如登录、验证码）。完成后点「归还」。
                </div>
              )}
            </div>
          );
        })}

        {/* P2/P3/P4：监听与回复规则（合成引擎）、媒体理解、只读试用、扩展能力登记表（已实测只读可用，其余未验证默认关闭） */}
        {cfg && <MediaListenPanel members={members} onNotify={onNotify} />}

        {/* 权限矩阵 + 成员卡 + 值班（复用办公室同一成员卡组件 SidebarMemberList） */}
        <div style={{ borderRadius: 14, border: '1px solid var(--border-glass)', background: 'var(--surface-island, rgba(255,255,255,0.03))', padding: 14, display: 'grid', gap: 12 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
            <div style={{ fontSize: 15, fontWeight: 700 }}>成员权限与值班</div>
            <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
              权限按「成员 × 平台」独立配置；默认未授权。点成员卡只查看/调整权限；设为或取消值班需显式按钮，点卡不会换人。值班身份不带来任何权限，未指定或成员失效时不兜底、不广播。
            </div>
          </div>
          {(['bili', 'douyin'] as PlatformKey[]).map((pk) => {
            const plabel = pk === 'bili' ? 'B 站' : '抖音';
            const pc = platformOf(cfg, pk);
            const duty = activeDuty?.[pk];
            const { rows, ghostIds } = listFor(pk);
            const effectiveDuty = duty?.member ?? null;
            return (
              <div key={pk} style={{ display: 'grid', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  <span style={{ fontWeight: 700, color: 'var(--text-primary)' }}>{plabel}</span>
                  <span>值班：{effectiveDuty ?? '未指定'}{duty?.reason ? `（${duty.reason}）` : ''}</span>
                </div>
                <div style={{ display: 'grid', gridTemplateColumns: 'minmax(220px, 300px) minmax(0, 1fr)', gap: 12, alignItems: 'start' }}>
                  <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 6, background: 'rgba(0,0,0,0.12)' }}>
                    <SidebarMemberList
                      members={rows}
                      selectedId={selected[pk]}
                      onSelect={(id) => setSelected((s) => ({ ...s, [pk]: s[pk] === id ? null : id }))}
                      renderTrailing={(member) => {
                        const isConfiguredDuty = pc.dutyMember === member.id;
                        const isEffectiveDuty = effectiveDuty === member.id;
                        const granted = grantedPoints(pc, member.id);
                        return (
                          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                            {granted > 0 && (
                              <span style={{ fontSize: 10.5, color: 'var(--text-secondary)', border: '1px solid var(--border-glass)', borderRadius: 99, padding: '1px 6px' }}>
                                {granted}/{PERMISSION_POINTS.length}
                              </span>
                            )}
                            {isEffectiveDuty && (
                              <span title="当前值班成员（按平台）" style={{ fontSize: 10.5, color: 'var(--accent-green)', border: '1px solid var(--accent-green)', borderRadius: 99, padding: '1px 6px' }}>
                                值班
                              </span>
                            )}
                            {isConfiguredDuty && !isEffectiveDuty && (
                              <span title={duty?.reason ?? '待生效'} style={{ fontSize: 10.5, color: '#ffd666', border: '1px solid #ffd666', borderRadius: 99, padding: '1px 6px' }}>
                                值班待生效
                              </span>
                            )}
                          </span>
                        );
                      }}
                    />
                    {rows.length === 0 && <div style={{ fontSize: 12, color: 'var(--text-secondary)', padding: 8 }}>暂无成员卡</div>}
                  </div>
                  <div>
                    {!selected[pk] && (
                      <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', padding: '8px 4px' }}>
                        选择左侧成员卡查看其在 {plabel} 的权限；点卡片不会改变值班成员。
                      </div>
                    )}
                    {selected[pk] && (() => {
                      const mid = selected[pk] as string;
                      const mrow = rows.find((x) => x.id === mid);
                      const perms = pc.members?.[mid] ?? {};
                      const isGhost = ghostIds.has(mid);
                      return (
                        <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 8 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap', fontSize: 12.5 }}>
                            <span style={{ fontWeight: 700 }}>{mrow?.name ?? mid}（{mid}）在 {plabel} 的权限</span>
                            {isGhost && <span style={{ color: '#ffd666', fontSize: 11.5 }}>已不在 UC 成员列表：不能设为值班；可取消其权限/值班</span>}
                            <span style={{ flex: 1 }} />
                            {pc.dutyMember === mid ? (
                              <button
                                className="ghost-btn"
                                disabled={!!busy}
                                onClick={() => void withBusy(`duty-${pk}`, () => patchPlatform(pk, { dutyMember: null }, `${plabel} 已取消值班成员`))}
                              >
                                取消值班
                              </button>
                            ) : (
                              <button
                                className="ghost-btn"
                                disabled={!!busy || isGhost}
                                title={isGhost ? '已失效成员不能设为值班' : `把 ${mrow?.name ?? mid} 设为 ${plabel} 值班成员`}
                                onClick={() => void withBusy(`duty-${pk}`, () => patchPlatform(pk, { dutyMember: mid }, `${plabel} 值班已设为 ${mrow?.name ?? mid}`))}
                              >
                                设为值班
                              </button>
                            )}
                          </div>
                          {PERMISSION_POINTS.map((pt) => {
                            const cur: MediaPolicy = (perms[pt.key] as MediaPolicy | undefined) ?? 'deny';
                            return (
                              <div key={pt.key} style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap', fontSize: 12.5 }}>
                                <span style={{ minWidth: 128 }}>{pt.label}{pt.p1 ? '' : '（P2+）'}</span>
                                <span style={{ color: 'var(--text-secondary)', minWidth: 220 }}>{pt.hint}</span>
                                <span style={{ flex: 1 }} />
                                {(['deny', 'ask', 'allow'] as MediaPolicy[]).map((pol) => (
                                  <button
                                    key={pol}
                                    className="ghost-btn"
                                    aria-pressed={cur === pol}
                                    disabled={!!busy || cur === pol}
                                    style={cur === pol ? { borderColor: pol === 'deny' ? 'var(--text-tertiary)' : pol === 'ask' ? '#ffd666' : 'var(--accent-green)', color: cur === pol ? '#fff' : undefined } : undefined}
                                    onClick={() => void withBusy(`perm-${pk}-${mid}-${pt.key}`, () => patchPlatform(pk, { members: { [mid]: { permissions: { [pt.key]: pol } } } }, `${mrow?.name ?? mid} · ${plabel} · ${pt.label} → ${POLICY_LABEL[pol]}`))}
                                  >
                                    {POLICY_LABEL[pol]}
                                  </button>
                                ))}
                              </div>
                            );
                          })}
                          <div>
                            <button
                              className="ghost-btn"
                              disabled={!!busy}
                              onClick={() => void withBusy(`revoke-${pk}-${mid}`, () => patchPlatform(pk, { members: { [mid]: null } }, `已撤销 ${mrow?.name ?? mid} 在 ${plabel} 的全部权限`))}
                            >
                              撤销该成员在 {plabel} 的全部权限
                            </button>
                          </div>
                        </div>
                      );
                    })()}
                  </div>
                </div>
              </div>
            );
          })}
        </div>

        {/* 待确认的「每次询问」批准 */}
        {(() => {
          const pending = (cfg?.approvals ?? []).filter((a) => a.status === 'pending');
          if (pending.length === 0) return null;
          return (
            <div style={{ borderRadius: 14, border: '1px solid rgba(255,214,102,0.45)', background: 'rgba(255,214,102,0.06)', padding: 14, display: 'grid', gap: 8 }}>
              <div style={{ fontSize: 15, fontWeight: 700 }}>待确认（每次询问）</div>
              {pending.map((a) => (
                <div key={a.id} style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap', fontSize: 12.5 }}>
                  <span>{a.member} 请求在「{a.platform === 'bili' ? 'B 站' : '抖音'}」执行：{a.summary || a.action}</span>
                  <span style={{ flex: 1 }} />
                  <button className="ghost-btn" disabled={!!busy} onClick={() => void withBusy(`apr-${a.id}`, async () => { await decideMediaApproval(a.id, true); onNotify('已允许一次（仅本次、绑定当前参数与页面版本）'); await refresh(); })}>允许一次</button>
                  <button className="ghost-btn" disabled={!!busy} onClick={() => void withBusy(`apr-${a.id}`, async () => { await decideMediaApproval(a.id, false); onNotify('已拒绝'); await refresh(); })}>拒绝</button>
                </div>
              ))}
            </div>
          );
        })()}

        {/* 审计 */}
        <div style={{ borderRadius: 14, border: '1px solid var(--border-glass)', background: 'var(--surface-island, rgba(255,255,255,0.03))', padding: 14, display: 'grid', gap: 8 }}>
          <div style={{ fontSize: 15, fontWeight: 700 }}>最近操作审计</div>
          {audit.length === 0 && <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>暂无记录</div>}
          <div style={{ display: 'grid', gap: 4, fontFamily: 'Consolas, monospace', fontSize: 11.5, color: 'var(--text-secondary)', maxHeight: 220, overflowY: 'auto' }}>
            {audit.slice().reverse().map((a, i) => (
              <div key={i}>{typeof a.ts === 'number' ? new Date(a.ts).toLocaleTimeString() : ''} · {String(a.member)} · {String(a.platform)} · {String(a.action)} · {a.allowed ? '✔ allowed' : '✘'} {String(a.code)}</div>
            ))}
          </div>
        </div>

        <div style={{ fontSize: 11.5, color: 'var(--text-tertiary)' }}>
          说明：P1 只接两平台账号身份、作品详情、一级评论与受限页面操作。数据目录统一在 data/media/&lt;gemini|bili|douyin&gt;/webview；Gemini 页面仍由「浏览器」页管理，媒体工具无权访问。
        </div>
      </div>
    </div>
  );
}
