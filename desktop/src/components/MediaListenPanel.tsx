import { Owners } from './MediaOwners';
import { MemberSelect, UcGlassSelect } from './UcGlassSelect';
import { useEffect, useState } from 'react';
import type { OfficeMember } from '../api/types';
import type { P2GroupConfig, P2PlatformConfig, P2TaskRecord } from '../api/client';
import { Toggle, type Draft } from './MediaWorkspace';
import type { Platform } from './MediaBrowser';

type Props = {
  platform: Platform;
  ownerUids: string[];
  ownerLabel: string;
  ownerUnwired: boolean;
  bindOwner: (ids: string[]) => Promise<boolean>;
  contacts: boolean;
  address: string;
  members: OfficeMember[];
  duty?: string | null;
  effective?: string | null;
  changeDuty: (v: string | null) => void;
  pc?: P2PlatformConfig;
  tasks: P2TaskRecord[];
  inbound?: import('../api/client').InboundStatus | null;
  pollInbox?: () => void;
  reconcile?: (taskId:string,messageId:string)=>void;
  queueOpen?: number;
  queueSource?: string;
  queueFallback?: boolean;
  queueStatus: 'loading' | 'failed' | 'ready';
  d: Draft;
  busy: boolean;
  save: (data: Record<string, unknown>) => void;
  onOpenTask?: (task: P2TaskRecord) => void;
};

const stateLabels: Record<string, string> = {
  queued: '排队（未唤醒/无有效值班）',
  woken: '已唤醒',
  claimed: '已认领',
  sending: '回复中',
  replied: '已回复',
  manual: '人工处理',
  unknown: '结果未知（不重发）',
  cancelled: '已取消',
};
const kindLabels: Record<string, string> = { dm: '私信', comment: '评论', group: '群聊' };

export function MediaListenPanel({
  platform,
  ownerUids,
  ownerLabel,
  ownerUnwired,
  bindOwner,
  contacts,
  address,
  members,
  duty,
  effective,
  changeDuty,
  pc,
  tasks,
  inbound,
  pollInbox,
  reconcile, queueOpen,
  queueSource,
  queueFallback,
  queueStatus,
  d,
  busy,
  save,
  onOpenTask,
}: Props) {
  const [receipts,setReceipts] = useState<Record<string,string>>({});
  const [kind, choose] = useState(0);
  const [id, edit] = useState('');
  const [search, find] = useState('');
  const [group, select] = useState('');
  const [changes, update] = useState<Record<string, string>>({});
  const [status, setStatus] = useState('');
  useEffect(() => { if (queueOpen && !contacts) {choose(3); setStatus('');} }, [queueOpen, contacts]);
  const data = pc?.whitelist ?? {};
  const blocked = pc?.blacklist ?? [];
  const groups = pc?.groups ?? {};
  const groupKeys = Object.keys(groups);
  const keys = kind === 1 ? Object.keys(data) : kind === 2 ? groupKeys : blocked;
  const target = id.trim();
  const disabled = busy || !pc;
  const labels = { dm: '私信', comments: '收到评论时唤醒', mentions: '提及' };
  const flags = { notify: '收到消息时唤醒', relay: '允许转交', reply: '允许自动回复' };
  const entry = data[target];
  const groupCfg: P2GroupConfig | undefined = groups[group];
  const commentEnabled = d.values['commentEnabled'] !== false;

  function field(key: string, label: string, v: number | string | null | undefined, min = 0) {
    return (
      <label className="mw-row">
        {label}
        <input
          disabled={disabled}
          type={typeof v === 'number' || v == null ? 'number' : 'text'}
          min={min}
          value={changes[key] ?? (v ?? '')}
          placeholder={v == null ? '默认' : undefined}
          onChange={(e) => update({ ...changes, [key]: e.target.value })}
        />
      </label>
    );
  }
  function num(key: string, fallback: number) {
    const raw = changes[key];
    return raw === undefined ? fallback : Math.max(0, Math.floor(Number(raw) || 0));
  }
  function saveEntry(key: string, patch: Record<string, unknown>) {
    save({ whitelist: { [key]: patch } });
    update(Object.fromEntries(Object.entries(changes).filter(([k]) => k !== key)));
  }

  if (!contacts) {
    const queue = tasks.filter((t) => !status || t.state === status);
    return (
      <div className="mw-split">
        <aside>
          {['值班与唤醒', '回复与频率', '定向转交', '处理队列'].map((t, i) => (
            <button key={t} aria-pressed={kind === i} onClick={() => choose(i)}>
              {t}
            </button>
          ))}
        </aside>
        <article key={kind} className="enter-swap">
          {!pc && <h3>规则服务暂不可用</h3>}
          {kind === 0 && (
            <>
              <div className="mw-line">
                <h2>值班成员</h2>
                <span className="mw-preview">{effective ? '值班中' : duty ? '待生效 / 排队' : '暂停分派'}</span>
              </div>
              <label className="mw-row">
                当前值班
                <MemberSelect
                  ariaLabel="当前值班"
                  disabled={disabled}
                  members={members}
                  value={duty ?? ''}
                  omit={pc?.backupDuty}
                  onChange={(v) => changeDuty(v || null)}
                />
              </label>
              <label className="mw-row">
                离线备用
                <MemberSelect
                  ariaLabel="离线备用"
                  disabled={disabled}
                  members={members}
                  value={pc?.backupDuty ?? ''}
                  omit={duty}
                  onChange={(v) => save({ backupDuty: v || null })}
                />
              </label>
              <p className="mw-status">统一唤醒只叫一名值班员，不经办公室广播；无有效值班员时排队，不兜底、不换班重置额度与对话。</p>
              <h3>监听规则</h3>
              {(Object.keys(labels) as (keyof typeof labels)[]).map((k) => (
                <Toggle
                  key={k}
                  label={labels[k]}
                  value={!!pc?.watch[k]}
                  disabled={disabled}
                  set={(v) => save({ watch: { [k]: v } })}
                />
              ))}
              <p className="mw-status">私信、评论唤醒分开；黑名单优先，陌生私信静默不进模型。主动查看由各宿主自动任务负责。</p>
            </>
          )}
          {kind === 1 && pc && (
            <>
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  save({
                    commentRules: {
                      ...pc.commentRules,
                      maxPerDay: num('maxPerDay', pc.commentRules?.maxPerDay ?? 20),
                      perAuthorMaxRounds: num('perAuthorMaxRounds', pc.commentRules?.perAuthorMaxRounds ?? 3),
                      cooldownSec: num('cooldownSec', pc.commentRules?.cooldownSec ?? 0),
                    },
                    replyLimits: {
                      ...pc.replyLimits,
                      perContactMax: num('perContactMax', pc.replyLimits.perContactMax),
                      windowSec: num('windowSec', pc.replyLimits.windowSec),
                      cooldownSec: num('replyCooldown', pc.replyLimits.cooldownSec),
                    },
                    mergeWindowMs: num('merge', pc.mergeWindowMs),
                  });
                }}
              >
                <h2>评论与联系人默认限制</h2>
                <div className="mw-row">
                  评论发言开关
                  <Toggle label="允许评论发言" value={commentEnabled} set={(v) => d.update({ commentEnabled: v })} />
                </div>
                <p className="mw-status">评论发言开关与来评唤醒分开；作品 ID 与关键词不再必填，选填过滤见下方「可选过滤」。</p>
                {field('maxPerDay', '每日来评唤醒上限（0=不唤醒）', pc.commentRules?.maxPerDay ?? 20)}
                {field('perAuthorMaxRounds', '同一评论者每小时最多轮数（0=不限）', pc.commentRules?.perAuthorMaxRounds ?? 3)}
                {field('cooldownSec', '评论冷却（秒）', pc.commentRules?.cooldownSec ?? 0)}
                <h3>联系人默认限制</h3>
                {field('perContactMax', '每人最多回复（条）', pc.replyLimits.perContactMax)}
                {field('windowSec', '统计时长（秒，≥60）', pc.replyLimits.windowSec, 60)}
                {field('replyCooldown', '冷却时间（秒）', pc.replyLimits.cooldownSec)}
                {field('merge', '连发合并（毫秒）', pc.mergeWindowMs)}
                <button className="mw-primary" disabled={busy}>
                  保存限制
                </button>
              </form>
              <details>
                <summary>可选评论过滤（作品 ID / 触发词，留空即不过滤）</summary>
                <label className="mw-row">
                  作品 ID（逗号分隔）
                  <input defaultValue={(pc.commentRules?.works ?? []).join(',')} disabled={disabled} onBlur={(e) => save({ commentRules: { works: e.target.value.split(/[,，]/).map((x) => x.trim()).filter(Boolean) } })} />
                </label>
                <label className="mw-row">
                  触发词（逗号分隔）
                  <input defaultValue={(pc.commentRules?.triggers ?? []).join(',')} disabled={disabled} onBlur={(e) => save({ commentRules: { triggers: e.target.value.split(/[,，]/).map((x) => x.trim()).filter(Boolean) } })} />
                </label>
              </details>
            </>
          )}
          {kind === 2 && pc && (
            <>
              <h2>允许转交给</h2>
              <p className="mw-status">这里保存 UC 成员身份；与外部平台发件人白名单完全分开，不因白名单授予工具权限。</p>
              {members.map((m) => (
                <Toggle
                  key={m.id}
                  label={m.name}
                  disabled={busy}
                  value={pc.relayTargets.includes(m.id)}
                  set={(v) =>
                    save({
                      relayTargets: v ? [...pc.relayTargets, m.id] : pc.relayTargets.filter((x) => x !== m.id),
                    })
                  }
                />
              ))}
            </>
          )}
          {kind === 3 && (
            <>
              <div className="mw-line">
                <h2>处理队列</h2>
                <span className="mw-grow" />
                <UcGlassSelect
                  ariaLabel="按状态筛选"
                  minWidth={140}
                  value={status}
                  options={[
                    { value: '', label: '全部状态' },
                    ...Object.entries(stateLabels).map(([k, v]) => ({ value: k, label: v })),
                  ]}
                  onChange={setStatus}
                />
              </div>
              <div className="mw-row">
                <div className="mw-grow">
                  <strong>{!inbound ? '采集状态不可用' : inbound.mode === 'disabled' ? '消息采集已关闭' : inbound.mode === 'synthetic' ? '模拟消息' : '当前网页采集 · 未实测'}</strong>
                  <div className="mw-status">
                    {inbound?.mode === 'synthetic' ? `仅处理测试数据，待采集 ${inbound.pendingSynthetic ?? 0} 条` :
                      inbound?.mode === 'real' ? (inbound.pollIntervalMs ? `配置间隔 ${inbound.pollIntervalMs / 1000} 秒` : '只检查已打开的页面') :
                        '保留已有队列记录，不表示正在监听。'}
                  </div>
                </div>
                {inbound && inbound.mode !== 'disabled' && pollInbox && (
                  <button disabled={busy} onClick={pollInbox}>{inbound.mode === 'synthetic' ? '检查模拟队列' : '检查当前页面'}</button>
                )}
              </div>
              {inbound?.poller && <p className="mw-status" role="status">
                {inbound.poller.running ? '轮询运行中' : '轮询已停止'} · {inbound.poller.rounds} 轮
                {inbound.poller.lastError ? ' · 上次检查异常，请核对账号和当前页面' : ''}
              </p>}
              {queueStatus === 'ready' && (
                <p className="mw-status" role="status">
                  {queueSource === 'synthetic-events-only' ? '仅模拟事件' : queueSource === 'mixed' ? '混合来源，请逐条核对' : queueSource === 'real-page-dom' ? '网页采集 · 未实测' : queueSource ? `来源：${queueSource}` : '事件来源未标明'}
                  {queueFallback ? ' · 来自配置快照' : ' · 最多显示 200 条'}
                  {' · 当前显示 '}{queue.length} 条
                </p>
              )}
              {queue.length ? (
                queue.map((t) => (
                  <details className="mw-task-row" key={t.id}>
                    <summary>
                      {String(t.id)} · {kindLabels[t.kind] ?? t.kind} · {stateLabels[t.state] ?? t.state}
                      {t.source === 'synthetic-source' ? ' · 模拟' : t.source === 'real-page-dom' ? ' · 网页采集' : ''}
                      {t.owner && ' · 本人'} {t.relay && ' · 点名转交'}
                    </summary>
                    <div className="mw-status">
                      {noticeText(t)}
                      {t.wakeDelivery && ` · 唤醒投递：${t.wakeDelivery}`}
                      {t.replyAttempts ? ` · 回复尝试：${t.replyAttempts}` : ''}
                      {t.sentMessageId ? ` · 平台消息：${t.sentMessageId}` : ''}
                    </div>
                    <div className="mw-status">引用：{(t.references ?? []).join(' | ') || '—'}</div>
                    {t._ucOrigin && <div className="mw-status">来源：{String(t._ucOrigin.source ?? 'unknown')}</div>}
                    {reconcile && t.kind==='dm' && ['unknown','sending'].includes(t.state) &&
                      ((inbound?.mode==='real' && t.source==='real-page-dom') || (inbound?.mode==='synthetic' && t.source==='synthetic-source')) && (
                      <div className="mw-line">
                        <input aria-label="已发消息 ID" placeholder="核对原会话后输入已发消息 ID" disabled={busy}
                          value={receipts[t.id]??''} onChange={e=>setReceipts({...receipts,[t.id]:e.target.value.trim()})}/>
                        <button disabled={busy || !receipts[t.id]} onClick={()=>reconcile(t.id,receipts[t.id])}>核对送达 · 不重发</button>
                      </div>)}
                    {onOpenTask && <button onClick={() => onOpenTask(t)}>在原会话核对</button>}
                  </details>
                ))
              ) : (
                <div className="mw-empty" role="status">
                  {queueStatus === 'failed' ? '队列读取失败，请刷新重试' : queueStatus === 'loading' ? '正在读取队列…' : status ? '没有符合当前筛选条件的任务' : '暂无任务'}
                </div>
              )}
            </>
          )}
        </article>
      </div>
    );
  }

  return (
    <div className="mw-split">
      <aside>
        {['用户本人', '白名单', '群聊', '黑名单'].map((t, i) => (
          <button
            key={i}
            aria-pressed={i === kind}
            onClick={() => {
              choose(i);
              edit('');
              find('');
              select('');
            }}
          >
            {t}
          </button>
        ))}
        {kind > 0 && (
          <>
            <input placeholder="搜索 ID" value={search} onChange={(e) => find(e.target.value)} />
            {keys
              .filter((k) => k.includes(search))
              .map((k) => (
                <button
                  key={k}
                  aria-pressed={(kind === 2 ? group : target) === k}
                  onClick={() => {
                    edit(k);
                    select(k);
                  }}
                >
                  {k}
                </button>
              ))}
          </>
        )}
      </aside>
      <article className="enter-swap" key={kind}>
        {kind === 0 ? (
          <>
            <div className="mw-line">
              <h2>{ownerLabel || address || '用户本人'}</h2>
            </div>
            <Owners
              platform={platform}
              ownerUids={ownerUids}
              label={ownerLabel}
              bind={bindOwner}
              busy={busy}
              unwired={ownerUnwired}
            />
            <h3>互动规则</h3>
            {['私信收发', '主动联系', '连续回复', '每日额度'].map((t) => (
              <div key={t} className="mw-row">
                {t}
                <strong>不限</strong>
              </div>
            ))}
            <p className="mw-status">本人私信可主动联系、自由回复、不占普通额度；直发正文免外部提示，引用/转发/图片/字幕及跨成员转交保留来源。</p>
          </>
        ) : (
          <>
            <div className="mw-line">
              <input
                className="mw-grow"
                placeholder={kind === 2 ? '群 ID' : '平台稳定用户 ID'}
                value={id}
                onChange={(e) => edit(e.target.value)}
              />
              {kind === 2 ? (
                <>
                  <button
                    disabled={disabled || !target}
                    onClick={() => {
                      select(target);
                      edit(target);
                    }}
                  >
                    选择群聊
                  </button>
                  {!!target && !groupKeys.includes(target) && (
                    <button
                      disabled={disabled || !target}
                      onClick={() => {
                        save({ groups: { [target]: { enabled: true, wake: true, reply: false, holdMinutes: 5 } } });
                        select(target);
                      }}
                    >
                      添加群聊
                    </button>
                  )}
                </>
              ) : kind === 1 ? (
                <button
                  disabled={disabled || !target || blocked.includes(target)}
                  onClick={() =>
                    save({ whitelist: { [target]: data[target] ? null : { notify: false, relay: false, reply: false } } })
                  }
                >
                  {data[target] ? '移出白名单' : '加入白名单'}
                </button>
              ) : (
                <button
                  disabled={disabled || !target}
                  onClick={() =>
                    save({
                      blacklist: blocked.includes(target)
                        ? blocked.filter((k) => k !== target)
                        : [...blocked, target],
                    })
                  }
                >
                  {blocked.includes(target) ? '解除拉黑' : '拉黑'}
                </button>
              )}
            </div>
            {kind === 1 && blocked.includes(target) && <h3>黑名单优先，已在黑名单中</h3>}
            {kind === 1 && entry && (
              <>
                {(Object.keys(flags) as (keyof typeof flags)[]).map((k) => (
                  <Toggle
                    key={k}
                    label={flags[k]}
                    disabled={disabled || blocked.includes(target)}
                    value={!!entry[k]}
                    set={(v) => saveEntry(target, { [k]: v })}
                  />
                ))}
                <h3>按人频率与轮数</h3>
                {field('perWindowMax' + target, '每段时间最多回复（条，空=默认）', entry.perWindowMax)}
                {field('windowSec' + target, '统计时长（秒，60..86400，空=默认）', entry.windowSec, 60)}
                {field('maxRounds' + target, '连续轮数（空=默认）', entry.maxRounds)}
                {field('cooldownSec' + target, '冷却（秒，空=默认）', entry.cooldownSec)}
                <button
                  disabled={disabled}
                  onClick={() =>
                    saveEntry(target, {
                      perWindowMax: changes['perWindowMax' + target] === undefined ? entry.perWindowMax : num('perWindowMax' + target, 0),
                      windowSec: changes['windowSec' + target] === undefined ? entry.windowSec : num('windowSec' + target, 3600),
                      maxRounds: changes['maxRounds' + target] === undefined ? entry.maxRounds : num('maxRounds' + target, 5),
                      cooldownSec: changes['cooldownSec' + target] === undefined ? entry.cooldownSec : num('cooldownSec' + target, 60),
                    })
                  }
                >
                  保存个人规则
                </button>
                <p className="mw-status">白名单只决定唤醒/转交/回复，不授予任何工具权限。</p>
              </>
            )}
            {kind === 2 && group && (
              <>
                <div className="mw-row">
                  <h2>{group}</h2>
                  <button
                    disabled={disabled}
                    onClick={() => {
                      save({ groups: { [group]: null } });
                      select('');
                      edit('');
                    }}
                  >
                    移除群聊
                  </button>
                </div>
                <div className="mw-row">
                  首次唤醒<strong>仅明确 @ 本平台账号</strong>
                </div>
                <p className="mw-status">昵称关键词与 @全体 无效，本人也遵守；同群同发言人有效交互滑动续期，旁人不续期。</p>
                {groupCfg ? (
                  <>
                    <Toggle
                      label="启用本群"
                      disabled={disabled}
                      value={groupCfg.enabled}
                      set={(v) => save({ groups: { [group]: { enabled: v } } })}
                    />
                    <Toggle
                      label="本群唤醒"
                      disabled={disabled}
                      value={groupCfg.wake}
                      set={(v) => save({ groups: { [group]: { wake: v } } })}
                    />
                    <div className="mw-row">
                      对话保持时间（分钟）
                      <input
                        aria-label="对话保持时间"
                        type="number"
                        min={1}
                        disabled={disabled}
                        value={groupCfg.holdMinutes}
                        onChange={(e) => save({ groups: { [group]: { holdMinutes: Math.max(1, Math.min(1440, +e.target.value || 5)) } } })}
                      />
                    </div>
                  </>
                ) : (
                  <div className="mw-empty">该群未配置，请点「添加群聊」</div>
                )}
              </>
            )}
            {!keys.length && <div className="mw-empty">暂无记录</div>}
          </>
        )}
      </article>
    </div>
  );
}

function noticeText(t: P2TaskRecord): string {
  const n = t.notice ?? t.reasonCode ?? '';
  if (!n) return '暂无原因码';
  const map: Record<string, string> = {
    duplicate: '持久化去重',
    'own-message': '防自回：本账号发出',
    'phone-replied': '手机已回，取消自动发送',
    'manual-self-replied': '人工已回复，取消自动发送',
    'wake-unknown-after-restart': '重启前唤醒结果未知，需人工核对',
    'send-result-unknown:restart': '重启前发送结果未知，禁止重复发送',
    'late-delivery-confirmed': '迟到送达回执已确认',
    'send-timeout-result-unknown': '发送超时结果不明，不重发',
    'conversation-moved-on': '会话已更新，不重发',
    'reply-limit-reached': '达到回复上限',
    'reply-cooldown': '冷却中',
    'owner-changed': '账号切换，作废旧任务',
    'wake-failed': '唤醒投递失败',
    'unknown-send': '发送结果不明，不重发',
    'no-effective-duty': '无有效值班员，排队不广播',
  };
  return map[n] ?? n;
}
