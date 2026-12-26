import { useCallback, useEffect, useState } from 'react';
import {
  fetchP2Config,
  fetchP4Catalog,
  mediaReadonlyTrial,
  p3Call,
  putP3Material,
  saveP2Config,
  type P2PlatformConfig,
  type P2View,
  type P4Item,
} from '../api/client';
import type { OfficeMember } from '../api/types';
import { SidebarMemberList } from './SidebarMemberList';

/**
 * P2 / P3 / P4 管理区（合成引擎与登记表）。
 *
 * 必须如实：这里管理的是 UC 自己的状态机/登记表；真实平台的私信事件、评论事件、字幕/取帧/转录素材仍没有接入事件源。
 * 只读试用区只调用已实测的只读能力（B 站搜索/推荐经真实网页会话实测；当前画面/字幕经本地 Chromium 实测）。
 */
type PlatformKey = 'bili' | 'douyin';
const PK: PlatformKey[] = ['bili', 'douyin'];
const PLABEL: Record<PlatformKey, string> = { bili: 'B 站', douyin: '抖音' };

function emptyP2(): P2PlatformConfig {
  return { watch: { dm: false, comments: false, mentions: false }, whitelist: {}, blacklist: [], commentRules: { works: [], triggers: [], maxPerHour: 0, cooldownSec: 30 }, replyLimits: { perContactMax: 0, windowSec: 3600, cooldownSec: 60 }, backupDuty: null, relayTargets: [], mergeWindowMs: 30000 };
}

function splitList(s: string): string[] {
  return s.split(/[\s,，;；]+/).map((x) => x.trim()).filter(Boolean);
}

export function MediaListenPanel({ members, onNotify }: { members: OfficeMember[]; onNotify: (m: string) => void }) {
  const [p2, setP2] = useState<P2View | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [platform, setPlatform] = useState<PlatformKey>('bili');
  const [wlText, setWlText] = useState('');
  const [wlFlags, setWlFlags] = useState({ notify: true, relay: false, reply: false });
  const [blText, setBlText] = useState('');
  const [worksText, setWorksText] = useState('');
  const [triggersText, setTriggersText] = useState('');
  const [perMax, setPerMax] = useState('0');
  const [cooldown, setCooldown] = useState('60');

  // P3 演示（合成素材）
  const [p3Text, setP3Text] = useState('');
  const [p3Out, setP3Out] = useState<Record<string, unknown> | null>(null);
  const [p3Sid, setP3Sid] = useState('BV1xx411c7mD');
  const [p3Sec, setP3Sec] = useState('37');
  // P4 目录
  const [p4, setP4] = useState<P4Item[] | null>(null);
  // 只读试用（管理页选一名成员，按其真实权限走 media_call；仅只读查询，不发消息/不互动）
  const [trialMember, setTrialMember] = useState<string>('');
  const [trialOut, setTrialOut] = useState<Record<string, unknown> | null>(null);
  const [trialKw, setTrialKw] = useState<string>('');

  const refresh = useCallback(async () => {
    const v = await fetchP2Config();
    if (v) { setP2(v); setError(null); } else setError('P2 编排接口不可达（媒体服务未运行？）');
    const c = await fetchP4Catalog(platform);
    setP4(c);
  }, [platform]);

  useEffect(() => { void refresh(); }, [refresh]);

  const pc: P2PlatformConfig = p2?.platforms?.[platform] ?? emptyP2();
  const dutyInfo = p2?.duties?.[platform];

  const run = useCallback(async (key: string, job: () => Promise<void>) => {
    if (busy) return;
    setBusy(key);
    try { await job(); } catch (e) { setError(String(e)); } finally { setBusy(null); }
  }, [busy]);

  const saveP2 = useCallback(async (patch: Record<string, unknown>, msg: string) => {
    const r = await saveP2Config(platform, patch);
    if (r.ok) { onNotify(msg); setError(null); } else { setError(r.error ?? '保存被拒绝'); onNotify(`保存失败：${r.error ?? ''}`); }
    await refresh();
  }, [platform, onNotify, refresh]);

  const syncInputs = useCallback(() => {
    setBlText(pc.blacklist.join(' '));
    setWorksText(pc.commentRules.works.join(' '));
    setTriggersText(pc.commentRules.triggers.join(' '));
    setPerMax(String(pc.replyLimits.perContactMax));
    setCooldown(String(pc.replyLimits.cooldownSec));
  }, [pc]);

  useEffect(() => { syncInputs(); /* eslint-disable-next-line react-hooks/exhaustive-deps */ }, [platform, p2 == null]);

  const inRoster = (id: string) => members.some((m) => m.id === id);

  return (
    <div style={{ borderRadius: 14, border: '1px solid var(--border-glass)', padding: 14, display: 'grid', gap: 12, background: 'rgba(255,255,255,0.02)' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
        <div style={{ fontSize: 15, fontWeight: 700 }}>消息监听与回复规则（P2 引擎）</div>
        <span style={{ fontSize: 12, color: '#ffd666' }}>
          仅状态机与编排，合成事件验证通过；真实平台的私信/评论事件源与发送适配器<b>未接入</b>，这里改的规则暂不会作用于真实消息。
        </span>
        <span style={{ flex: 1 }} />
        <div style={{ display: 'inline-flex', gap: 4 }}>
          {PK.map((k) => (
            <button key={k} className="ghost-btn" onClick={() => setPlatform(k)} style={{ borderColor: platform === k ? 'var(--accent-green)' : undefined }} aria-pressed={platform === k}>{PLABEL[k]}</button>
          ))}
        </div>
        <button className="ghost-btn" onClick={() => void run('refresh', refresh)} disabled={!!busy}>刷新</button>
      </div>
      {error && <div role="alert" style={{ fontSize: 12, color: '#ffd666' }}>{error}</div>}
      {!p2 && <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>读取中…</div>}
      {p2 && (
        <>
          <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
            生效值班（来自媒体账号页的值班设置）：{dutyInfo?.duty?.member ?? '未指定/失效'}；显式备用：{dutyInfo?.backupDuty ?? '未配置'}。陌生人与空白名单默认不唤醒、不自动回复；黑名单优先；未指定值班或成员失效时只排队，不兜底、不广播。唤醒经媒体用途绑定（purpose=media）投给唯一值班员；无绑定只排队，不回退办公室。
          </div>
          <div style={{ display: 'flex', gap: 14, flexWrap: 'wrap', fontSize: 12.5, alignItems: 'center' }}>
            <span>分别开关：</span>
            {(['dm', 'comments', 'mentions'] as const).map((k) => (
              <label key={k} style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
                <input type="checkbox" disabled={!!busy} checked={pc.watch[k]} onChange={(e) => void saveP2({ watch: { [k]: e.target.checked } }, `${PLABEL[platform]} ${k === 'dm' ? '私信' : k === 'comments' ? '评论' : '提及'}${e.target.checked ? ' 监听已开' : ' 监听已关'}`)} />
                {k === 'dm' ? '私信' : k === 'comments' ? '评论' : '提及'}
              </label>
            ))}
          </div>

          {/* 私信白名单 */}
          <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 8 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>私信白名单（按平台稳定发件人 ID；黑名单优先）</div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
              <input className="mono" placeholder="发件人稳定 ID（如 UID…）" value={wlText} onChange={(e) => setWlText(e.target.value)} style={{ minWidth: 200, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
              {(['notify', 'relay', 'reply'] as const).map((f) => (
                <label key={f} style={{ display: 'inline-flex', gap: 4, alignItems: 'center' }}>
                  <input type="checkbox" checked={wlFlags[f]} onChange={(e) => setWlFlags((s) => ({ ...s, [f]: e.target.checked }))} />
                  {f === 'notify' ? '允许通知/唤醒值班' : f === 'relay' ? '点名时可转交' : '允许自动回复'}
                </label>
              ))}
              <button className="ghost-btn" disabled={!!busy || !wlText.trim()} onClick={() => void run('wl-add', async () => { await saveP2({ whitelist: { [wlText.trim()]: wlFlags } }, `已加入白名单：${wlText.trim()}`); setWlText(''); })}>加入/更新白名单</button>
            </div>
            {Object.keys(pc.whitelist).length === 0 && <div style={{ fontSize: 12, color: 'var(--text-tertiary)' }}>白名单为空：任何来信都不会唤醒或自动回复。</div>}
            {Object.entries(pc.whitelist).map(([id, e]) => (
              <div key={id} style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap', fontSize: 12.5 }}>
                <span className="mono">{id}</span>
                <span style={{ color: 'var(--text-secondary)' }}>通知 {e.notify ? '✓' : '✗'} · 转交 {e.relay ? '✓' : '✗'} · 回复 {e.reply ? '✓' : '✗'}</span>
                <span style={{ flex: 1 }} />
                <button className="ghost-btn" disabled={!!busy} onClick={() => void run(`wl-rm-${id}`, () => saveP2({ whitelist: { [id]: null } }, `已移出白名单：${id}`))}>移除</button>
              </div>
            ))}
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
              <input className="mono" placeholder="黑名单稳定 ID（空格分隔）" value={blText} onChange={(e) => setBlText(e.target.value)} style={{ minWidth: 260, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
              <button className="ghost-btn" disabled={!!busy} onClick={() => void run('bl-save', () => saveP2({ blacklist: splitList(blText) }, '黑名单已保存（优先于白名单）'))}>保存黑名单</button>
            </div>
          </div>

          {/* 评论规则 */}
          <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 8 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>公开评论触发规则（仅白名单内的指定作品 + 触发词 + 频率上限）</div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
              <input placeholder="作品范围（id 空格分隔，如 BV…）" value={worksText} onChange={(e) => setWorksText(e.target.value)} style={{ minWidth: 240, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
              <input placeholder="触发词（空格分隔）" value={triggersText} onChange={(e) => setTriggersText(e.target.value)} style={{ minWidth: 200, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
              <label>每小时上限 <input value={pc.commentRules.maxPerHour} disabled style={{ width: 40 }} /></label>
              <button className="ghost-btn" disabled={!!busy} onClick={() => void run('cr-save', () => saveP2({ commentRules: { works: splitList(worksText), triggers: splitList(triggersText) } }, '评论触发范围与触发词已保存'))}>保存作品范围与触发词</button>
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>作品范围为空、触发词为空或每小时上限为 0 时一律不唤醒。</div>
          </div>

          {/* 自动回复限制与备用 */}
          <div style={{ display: 'flex', gap: 10, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
            <label style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
              每联系人自动回复上限
              <input value={perMax} onChange={(e) => setPerMax(e.target.value.replace(/[^0-9]/g, ''))} style={{ width: 56, padding: '3px 6px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
            </label>
            <label style={{ display: 'inline-flex', gap: 6, alignItems: 'center' }}>
              冷却（秒）
              <input value={cooldown} onChange={(e) => setCooldown(e.target.value.replace(/[^0-9]/g, ''))} style={{ width: 64, padding: '3px 6px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
            </label>
            <button className="ghost-btn" disabled={!!busy} onClick={() => void run('lim-save', () => saveP2({ replyLimits: { perContactMax: Number(perMax) || 0, cooldownSec: Number(cooldown) || 0 } }, '自动回复上限已保存（上限 0 表示不自动回复）'))}>保存回复限制</button>
            <span style={{ flex: 1 }} />
          </div>

          {/* 内部成员选择（成员卡）：只在办公室成员列表里点选，都是 UC 成员身份域；外部发件人白名单仍用上面的平台稳定 ID 输入，两者不混用 */}
          <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 8 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>内部成员：显式备用值班 与 可被点名转交的成员（UC 成员卡，来自办公室成员列表）</div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
              外部私信/评论的发件人白名单用的是平台稳定 ID（上面的输入框），不是这里的成员卡。只有内部值班、备用、点名转交对象才用成员卡选择。备用值班：{pc.backupDuty ? members.find((m) => m.id === pc.backupDuty)?.name ?? `${pc.backupDuty}（已不在成员列表）` : '未配置（主值班离线时只排队）'}
            </div>
            <SidebarMemberList
              members={members}
              selectedId={null}
              onSelect={(id) => {
                if (!id) return;
                // 点成员卡 = 切换该成员的「显式备用值班」：已是备用 → 取消；否则设为备用（仅在主值班离线时接替，不广播）
                void run('bk-' + id, () => saveP2({ backupDuty: pc.backupDuty === id ? null : id }, pc.backupDuty === id ? '已取消显式备用值班' : `备用值班已设为 ${id}（仅在值班离线时接替）`));
              }}
              renderTrailing={(m) => (
                <span style={{ display: 'inline-flex', gap: 6, alignItems: 'center', fontSize: 11.5 }}>
                  {pc.backupDuty === m.id && <span style={{ color: 'var(--accent-green)' }}>备用值班</span>}
                  <span
                    role="button"
                    tabIndex={0}
                    className="ghost-btn"
                    style={{ padding: '1px 6px', fontSize: 11, borderColor: (pc.relayTargets ?? []).includes(m.id) ? 'var(--accent-green)' : undefined }}
                    onClick={(e) => { e.stopPropagation(); const cur = pc.relayTargets ?? []; const next = cur.includes(m.id) ? cur.filter((x) => x !== m.id) : [...cur, m.id]; void run('rt-' + m.id, () => saveP2({ relayTargets: next }, next.includes(m.id) ? `${m.id} 可被点名转交` : `${m.id} 不再接收点名转交`)); }}
                    onKeyDown={(e) => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); (e.currentTarget as HTMLElement).click(); } }}
                  >
                    {(pc.relayTargets ?? []).includes(m.id) ? '可点名转交 ✓' : '允许被点名转交'}
                  </span>
                </span>
              )}
            />
            {pc.backupDuty && !inRoster(pc.backupDuty) && (
              <div style={{ fontSize: 12, color: '#ffd666', display: 'flex', gap: 8, alignItems: 'center' }}>
                <span>当前备用值班 {pc.backupDuty} 已不在成员列表（不会被接替）</span>
                <button className="ghost-btn" disabled={!!busy} onClick={() => void run('bk-clear', () => saveP2({ backupDuty: null }, '已清除失效的备用值班'))}>清除</button>
              </div>
            )}
            <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>可被点名转交：{((pc.relayTargets ?? []).length ? (pc.relayTargets ?? []).map((id) => members.find((m) => m.id === id)?.name ?? id).join('、') : '无（任何点名都不会转交，仍按值班员处理）')}</div>
          </div>

          {/* 任务/审计 */}
          <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 6 }}>
            <div style={{ fontSize: 13, fontWeight: 600 }}>值班任务与处理记录（仅引用，不含私信正文）</div>
            {(p2.tasks ?? []).length === 0 && <div style={{ fontSize: 12, color: 'var(--text-tertiary)' }}>还没有任务。真实平台的监听事件接入前，这里只会出现测试注入的合成任务。</div>}
            <div style={{ display: 'grid', gap: 4, fontSize: 12, maxHeight: 200, overflowY: 'auto' }}>
              {(p2.tasks ?? []).slice().reverse().map((t, i) => (
                <div key={String(t.id ?? i)} className="mono">
                  {String(t.platform)} · {String(t.kind)} · {String(t.state)} · 目标 {String(t.target ?? '—')} · 认领 {String(t.assignee ?? '—')} · 引用 {Array.isArray(t.references) ? t.references.join(',') : ''}{t.notice ? ` · ${String(t.notice)}` : ''}
                </div>
              ))}
            </div>
          </div>
        </>
      )}

      {/* P3 合成素材演示 */}
      <div style={{ borderRadius: 10, border: '1px solid rgba(255,214,102,0.35)', padding: 10, display: 'grid', gap: 8 }}>
        <div style={{ fontSize: 13, fontWeight: 600 }}>媒体理解（P3 合成素材演示；另可经 media_call 读当前页原生字幕/画面，见只读试用）</div>
        <div style={{ fontSize: 12, color: '#ffd666' }}>真实平台的字幕、按时间取帧、音频转录适配器<b>未接入</b>。下面用一份页面内合成的素材（字幕/帧/转录都是测试数据）演示链接识别、字幕正文、取帧与转录的返回与降级。</div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
          <input placeholder="粘贴含链接的分享文本" value={p3Text} onChange={(e) => setP3Text(e.target.value)} style={{ flex: 1, minWidth: 240, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
          <button className="ghost-btn" disabled={!!busy} onClick={() => void run('p3-rec', async () => { setP3Out(await p3Call('recognize', { text: p3Text })); })}>识别链接</button>
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
          <input value={p3Sid} onChange={(e) => setP3Sid(e.target.value)} style={{ width: 170, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
          <input value={p3Sec} onChange={(e) => setP3Sec(e.target.value.replace(/[^0-9.]/g, ''))} style={{ width: 56, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
          <button className="ghost-btn" disabled={!!busy} onClick={() => void run('p3-demo', async () => {
            const r = await putP3Material({ platform: 'bili', contentId: p3Sid, title: '页面内合成素材（演示用）', restricted: false, subtitles: [{ from: 0, to: 4, text: '第一句合成字幕' }, { from: 34.5, to: 37.2, text: '第三十七秒这里出现了合成标记' }], frames: [{ at: 0, label: 'frame-0000' }, { at: 10, label: 'frame-0010' }, { at: 36.8, label: 'frame-0036.8' }], transcript: [{ from: 34, to: 38, text: '旁白：第三十七秒的合成标记' }] });
            if (!r.ok) { onNotify(`登记合成素材失败：${r.error ?? ''}`); return; }
            const [s, f, t] = await Promise.all([
              p3Call('subtitles', { platform: 'bili', contentId: p3Sid, account: 'ui-demo' }),
              p3Call('frame', { platform: 'bili', contentId: p3Sid, account: 'ui-demo', atSec: Number(p3Sec) || 0 }),
              p3Call('transcript', { platform: 'bili', contentId: p3Sid, account: 'ui-demo' }),
            ]);
            setP3Out({ subtitles: s, frame: f, transcript: t });
          })}>登记合成素材并试读</button>
        </div>
        {p3Out && <pre className="mono" style={{ margin: 0, fontSize: 11.5, color: 'var(--text-secondary)', maxHeight: 180, overflow: 'auto', whiteSpace: 'pre-wrap' }}>{JSON.stringify(p3Out, null, 2)}</pre>}
      </div>

      {/* 只读试用（P4 + 当前画面/字幕）：只读查询，不改账号、不发消息、不互动 */}
      <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 8 }}>
        <div style={{ fontSize: 13, fontWeight: 600 }}>只读试用（以所选成员身份经 media_call 执行；严格只读）</div>
        <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>仅执行已实测的只读能力：B 站搜索/推荐（已真实实测）；当前画面/字幕（本地 Chromium 实测，线上未验）。仍需账号确认 + 成员对该权限点有 allow + 实例在线；默认拒绝、不写账号、不发消息、不互动。抖音未实测能力会明确返回 capability-unverified。</div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center', fontSize: 12.5 }}>
          <select value={trialMember} onChange={(e) => setTrialMember(e.target.value)} style={{ padding: '3px 6px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }}>
            <option value="">选择成员（需已授权 public_browse）…</option>
            {members.map((m) => <option key={m.id} value={m.id}>{m.name}（{m.id}）</option>)}
          </select>
          <input placeholder="搜索词（中文可）" value={trialKw} onChange={(e) => setTrialKw(e.target.value)} style={{ minWidth: 160, padding: '4px 8px', borderRadius: 8, background: 'var(--bg-terminal)', border: '1px solid var(--border-glass)', color: 'var(--text-primary)' }} />
          {platform === 'bili' && (
            <button className="ghost-btn" disabled={!!busy || !trialMember} onClick={() => void run('trial-search', async () => {
              if (!trialMember) return;
              const r = await mediaReadonlyTrial(trialMember, platform, 'p4:search', { keyword: trialKw || '动画' });
              setTrialOut(r);
              onNotify(r.ok === true ? `${PLABEL[platform]} 只读搜索完成（${Array.isArray((r.data as Record<string, unknown> | undefined)?.items) ? ((r.data as Record<string, unknown>).items as unknown[]).length : 0} 条）` : `搜索未成功：${String(r.code ?? r.missing_reason ?? '未知')}`);
            })}>只读搜索</button>
          )}
          {platform === 'bili' && (
            <button className="ghost-btn" disabled={!!busy || !trialMember} onClick={() => void run('trial-feed', async () => {
              if (!trialMember) return;
              const r = await mediaReadonlyTrial(trialMember, platform, 'p4:recommend_feed', {});
              setTrialOut(r);
              onNotify(r.ok === true ? 'B 站只读推荐完成' : `推荐未成功：${String(r.code ?? r.missing_reason ?? '未知')}`);
            })}>只读推荐流</button>
          )}
          <span style={{ flex: 1 }} />
          {trialOut && <button className="ghost-btn" onClick={() => setTrialOut(null)}>清空结果</button>}
        </div>
        {trialOut && (
          <div style={{ fontSize: 12 }}>
            <div style={{ color: trialOut.ok === true ? 'var(--accent-green)' : '#ffd666' }}>
              结果：{trialOut.ok === true ? '成功（真实/只读）' : `未成功 · ${String(trialOut.code ?? '')}`}{trialOut.verifiedOnRealSite === true ? ' · 已真实站点实测' : ''}{trialOut.syntheticRegression === true ? ' · 合成回归' : ''}
              {trialOut.missing_reason ? ` · ${String(trialOut.missing_reason)}` : ''}
            </div>
            <pre className="mono" style={{ margin: '4px 0 0', fontSize: 11, color: 'var(--text-secondary)', maxHeight: 160, overflow: 'auto', whiteSpace: 'pre-wrap' }}>{JSON.stringify(trialOut, null, 2).slice(0, 4000)}</pre>
          </div>
        )}
      </div>

      {/* P4 登记表 */}
      <div style={{ borderRadius: 10, border: '1px solid var(--border-glass)', padding: 10, display: 'grid', gap: 6 }}>
        <div style={{ fontSize: 13, fontWeight: 600 }}>扩展能力（P4 · {PLABEL[platform]}）：已实测的只读查询可经 media_call 调用；其余未验证默认关闭</div>
        <div style={{ fontSize: 12, color: '#ffd666' }}>当前为管理页元数据视图（未认证成员）：policy 一律显示 deny、available 为 false；实际调用需认证成员 + 账号确认 + 成员授权 + 在线实例。B 站搜索/推荐已用真实网页会话实测；抖音与其余能力未实测、默认拒绝。</div>
        {!p4 && <div style={{ fontSize: 12, color: 'var(--text-tertiary)' }}>目录不可达</div>}
        {p4 && (
          <div style={{ display: 'grid', gap: 4, fontSize: 12 }}>
            {p4.map((c) => (
              <div key={c.id} style={{ display: 'flex', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
                <span className="mono" style={{ minWidth: 130 }}>{c.id}</span>
                <span style={{ color: 'var(--text-secondary)', minWidth: 210 }}>{c.scope}</span>
                <span style={{ color: 'var(--text-tertiary)' }}>权限点 {c.permissionPoint}（{c.policy}）</span>
                {c.verifiedOnRealSite ? (
                  <span style={{ color: 'var(--accent-green)' }}>已实测 · {c.available ? '可调用' : '当前未放行（需成员授权/账号确认/实例在线）'}</span>
                ) : (
                  <span style={{ color: '#ffd666' }}>未验证 · 默认关闭（隔离回归模式才执行合成端点）</span>
                )}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
