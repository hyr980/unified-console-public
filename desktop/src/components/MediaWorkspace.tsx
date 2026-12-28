import { UcGlassSelect, MemberSelect, glassOptions } from './UcGlassSelect';
import { useState, useEffect, useRef } from 'react';
import { Coins } from 'lucide-react';
import { fetchMediaFrame, fetchP4Catalog, mediaReadonlyTrial, p3Call, putP3Material, type P4Item } from '../api/client';
import type { OfficeMember } from '../api/types';
import type { Platform } from './MediaBrowser';

// Service-backed draft. Values are persisted via /api/config (interaction) or /api/p2/config.
// Only explicitly marked unavailable keys remain preview-only; never mix previews into service-backed policy or identity.
type Value = string | number | boolean;
type Values = Record<string, Value>;
type Patch = Record<string, Value | null>;
export function useDraft(scope: Platform, saved: Values, onSave: (patch: Patch) => Promise<void>) {
  // Only overlay unacknowledged edits for this platform. Keep writes in input order.
  const [pending, setPending] = useState<{ scope: Platform; patch: Patch }[]>([]);
  const tail = useRef(Promise.resolve());
  const values = { ...saved };
  for (const edit of pending) {
    if (edit.scope !== scope) continue;
    for (const [key, value] of Object.entries(edit.patch)) {
      if (value === null) delete values[key];
      else values[key] = value;
    }
  }
  function update(patch: Patch) {
    if (!Object.keys(patch).length) return;
    const edit = { scope, patch };
    setPending((prev) => [...prev, edit]);
    tail.current = tail.current.then(() => onSave(patch)).finally(() => {
      setPending((prev) => prev.filter((item) => item !== edit));
    });
  }
  return {
    values,
    update,
    reset: (key: string) => {
      const keys = Object.keys(values).filter((k) => k.startsWith(key + '/'));
      update(Object.fromEntries(keys.map((k) => [k, null])));
    },
  };
}
export type Draft = ReturnType<typeof useDraft>;
export function Preview({ label = '仅预览', title = '当前后端尚未接通该字段，仅本地预览' }: { label?: string; title?: string }) {
  return (
    <span className="mw-preview" title={title}>
      {label}
    </span>
  );
}
export function Unwired({ name }: { name: string }) {
  return <span className="mw-status" title={`${name} 接口尚未接通`}>未接通</span>;
}
/** 如实展示外部工具结果的来源标记与防注入提醒；本人直发正文免提示。 */
export function OriginNote({ data }: { data?: Record<string, unknown> }) {
  const origin = (data?._ucOrigin ?? data?.origin) as Record<string, unknown> | undefined;
  if (!origin) return null;
  return (
    <div className="mw-origin" title="来源标记来自后端，前端如实展示，不据此授予任何工具权限">
      <strong>来源：{String(origin.source ?? 'unknown')}</strong>
      {typeof origin.warning === 'string' && <span>{origin.warning}</span>}
      {typeof origin.scope === 'string' && <span>{origin.scope}</span>}
      {typeof origin.label === 'string' && <span>称呼：{origin.label}</span>}
    </div>
  );
}
export function Toggle({
  label,
  value,
  set,
  disabled = false,
}: {
  label: string;
  value: boolean;
  set: (v: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <div className="mw-row">
      {label}
      <button
        className="mw-switch"
        role="switch"
        aria-label={label}
        aria-checked={value}
        disabled={disabled}
        onClick={() => set(!value)}
      >
        <i />
      </button>
    </div>
  );
}
export function Fields({
  d,
  prefix,
  names,
  mode = 'toggle',
}: {
  d: Draft;
  prefix: string;
  names: string;
  mode?: 'policy' | 'toggle' | 'limit' | 'text';
}) {
  return (
    <>
      {names
        .split(' ')
        .filter(Boolean)
        .map((desc) => {
          const [label, count = '5', unit = '条'] = desc.split(':');
          const k = prefix + '/' + label,
            v = d.values[k],
            change = (n: Value) => d.update({ [k]: n });
          if (mode === 'toggle') return <Toggle key={k} label={label} value={!!v} set={change} />;
          return (
            <div className="mw-row" key={k}>
              {label}
              {mode === 'policy' ? (
                <div className="mw-seg">
                  {['继承', '禁止', '询问', '允许'].map((t) => (
                    <button key={t} aria-pressed={(v ?? '继承') === t} onClick={() => change(t)}>
                      {t}
                    </button>
                  ))}
                </div>
              ) : mode === 'text' ? (
                <input aria-label={label} value={String(v ?? '')} onChange={(e) => change(e.target.value)} />
              ) : (
                <div className="mw-line">
                  {v !== -1 && (
                    <>
                      <input
                        type="number"
                        aria-label={label}
                        min={0}
                        value={Number(v ?? count)}
                        onChange={(e) => change(Math.max(0, Math.floor(+e.target.value)))}
                      />
                      {unit}
                    </>
                  )}
                  <button aria-pressed={v === -1} onClick={() => change(v === -1 ? Number(count) : -1)}>
                    不限
                  </button>
                </div>
              )}
            </div>
          );
        })}
    </>
  );
}
export function WindowLimit({ d, id }: { d: Draft; id: string }) {
  return (
    <div className="mw-row">
      回复频率
      <div className="mw-line">
        每
        <input
          aria-label="间隔"
          type="number"
          min="1"
          value={Number(d.values[id + '/gap'] ?? 30)}
          onChange={(e) => d.update({ [id + '/gap']: Math.max(1, +e.target.value) })}
        />
        <UcGlassSelect
          ariaLabel="时间单位"
          minWidth={78}
          options={glassOptions(['秒', '分钟', '小时', '天'])}
          value={String(d.values[id + '/unit'] ?? '分钟')}
          onChange={(v) => d.update({ [id + '/unit']: v })}
        />
        最多
        <input
          aria-label="回复条数"
          type="number"
          min="0"
          value={Number(d.values[id + '/max'] ?? 5)}
          onChange={(e) => d.update({ [id + '/max']: Math.max(0, Math.floor(+e.target.value)) })}
        />{' '}
        条
      </div>
    </div>
  );
}
const policies: Record<string, [string, string, string?]> = {
  通用限制: ['', '每日私信:50 每日主动联系:5 对话冷却:15:分钟'],
  评论与回复: ['', '每日评论:20'],
  私信互动: [
    '主动发起私信 回复私信 发送图片 发送视频 分享链接 发送文件',
    '每日主动私信:5 每日回复:50 每人每小时:10 无回复连发上限:3 冷却:30:分钟',
  ],
  群聊互动: [
    '主动发言 发送图片 发送视频 分享作品',
    '每日发言:30',
  ],
  点赞与收藏: [
    '点赞作品 收藏作品 转发作品',
    '每日作品点赞:30 每日收藏:10 每日转发:3 最短间隔:10:秒',
  ],
  关注与粉丝: ['关注 取消关注 移除粉丝 拉黑', '每日关注:3 每日取关:0 间隔:5:分钟', '保护原有关注'],
  内容发布: ['上传素材 发布作品', '每日投稿:2 最短间隔:30:分钟'],
  主动行为: ['搜索视频 浏览推荐', ''],
  安静时段: ['', '', '启用免打扰 本人消息例外'],
};
export function Policy({ d, members, p, coinEnabled, coinDailyLimit, onCoin }: {
  d: Draft;
  members: OfficeMember[];
  p: Platform;
  coinEnabled?: boolean;
  coinDailyLimit?: number;
  onCoin?: (enabled: boolean, dailyLimit: number) => void;
}) {
  const [cat, pick] = useState('通用限制'),
    [member, set] = useState('');
  const coin = cat === '投币';
  const comments = cat === '评论与回复';
  const enabled = d.values['commentEnabled'] !== false;
  const coinUnlimited = (coinDailyLimit ?? 0) === -1;
  const id = 'interaction/' + member + '/' + cat,
    [actions, limits, flags] = policies[cat] ?? ['', ''];
  return (
    <div className="mw-split">
      <aside>
        {Object.keys(policies)
          .flatMap((k) => (k === '点赞与收藏' && p === 'bili' ? [k, '投币'] : [k]))
          .map((k) => (
            <button key={k} aria-pressed={cat === k} onClick={() => pick(k)}>
              {k === '投币' && <Coins />}
              {k}
            </button>
          ))}
      </aside>
      <article key={id} className="enter-swap">
        <div className="mw-line">
          <h2>{cat}</h2>
          <span className="mw-grow" />
          <MemberSelect
            ariaLabel="策略范围"
            members={members}
            value={member}
            placeholder="账号共享"
            onChange={set}
          />
          <button onClick={() => d.reset(id)}>重置</button>
        </div>
        <p className="mw-status">
          {coin ? '投币按账号共享额度，每日零点（北京时间）刷新。' :
            cat === '安静时段' ? '按北京时间执行，跨午夜有效。开始和结束相同表示全天。账号和成员规则同时生效。' :
            cat === '点赞与收藏' ? '作品点赞、收藏和转发分别计数，已激活的按钮不会重复点击。' :
            cat === '关注与粉丝' ? '取关、拉黑、移除粉丝均需逐次批准。开启保护后禁止取消关注。' :
            cat === '通用限制' ? '重复消息去重与人工/手机已回取消均默认强制开启；达到上限自动拦截不重发。' :
            '账号和成员限制同时生效（仅收紧、不覆盖基础权限）。'}
        </p>
        {cat === '通用限制' && (
          <>
            <div className="mw-row">
              <span>超限处理 · 账号共享</span>
              <UcGlassSelect
                ariaLabel="超限处理"
                options={glassOptions(['拦截', '通知', '申请审批'])}
                value={String(d.values['interaction//通用限制/超限处理'] ?? '拦截')}
                disabled={!!member}
                onChange={(v) => d.update({ 'interaction//通用限制/超限处理': v })}
              />
            </div>
            <p className="mw-status">
              {member ? '切换到账号共享后可修改。' : ''}
              通知会在 UC 内提示。申请审批后，成员须用原参数和批准单重试一次。零额度、投币上限和冷却期只能拦截，不能放行。
            </p>
          </>
        )}
        {coin && (
          <>
            <Toggle
              label="允许投币（独立开关，不做支付充值）"
              value={!!coinEnabled}
              disabled={p !== 'bili' || !onCoin}
              set={(v) => onCoin?.(v, coinDailyLimit ?? 0)}
            />
            <div className="mw-row">
              每日投币额度
              <div className="mw-line">
                {!coinUnlimited && (
                  <>
                    <input
                      aria-label="每日投币额度"
                      type="number"
                      min={0}
                      disabled={p !== 'bili' || !onCoin}
                      value={Math.max(0, Number(coinDailyLimit ?? 0))}
                      onChange={(e) => onCoin?.(!!coinEnabled, Math.max(0, Math.floor(+e.target.value)))}
                    />
                    枚
                  </>
                )}
                <button
                  disabled={p !== 'bili' || !onCoin}
                  aria-pressed={coinUnlimited}
                  onClick={() => onCoin?.(!!coinEnabled, coinUnlimited ? 5 : -1)}
                >
                  {coinUnlimited ? '恢复额度' : '不限'}
                </button>
              </div>
            </div>
          </>
        )}
        {cat === '群聊互动' && <h3>首次仅 @ 本账号 · 按群和发言人续期（在「联系人 → 群聊」逐群配置）</h3>}
        {comments && (
          <>
            <Toggle
              label="评论发言开关（独立于来评唤醒）"
              value={enabled}
              set={(v) => d.update({ 'commentEnabled': v })}
            />
            <div className="mw-row">
              来评唤醒
              <span className="mw-status">在「消息与值班 → 监听规则」开关</span>
            </div>
            <p className="mw-status">每日上限与同人连续轮数在「消息与值班 → 回复与频率」保存；作品 ID 与关键词不再必填。</p>
          </>
        )}
        <Fields
          d={d}
          prefix={id}
          names={actions + (p === 'bili' && cat === '主动行为' ? ' 弹幕' : '')}
          mode="policy"
        />
        {flags && <Fields d={d} prefix={id} names={flags} />}
        {cat === '安静时段' &&
          ['开始', '结束'].map((t, i) => (
            <label key={t} className="mw-row">
              {t}
              <input
                type="time"
                value={String(d.values[id + '/' + t] ?? (i ? '08:00' : '23:00'))}
                onChange={(e) => d.update({ [id + '/' + t]: e.target.value })}
              />
            </label>
          ))}
        {limits && (!comments || enabled) && (
          <>
            <h3>频率限制</h3>
            {cat === '群聊互动' && <WindowLimit d={d} id={id} />}
            <Fields d={d} prefix={id} names={limits} mode="limit" />
          </>
        )}
      </article>
    </div>
  );
}
export function Tools({ p, members }: { p: Platform; members: OfficeMember[] }) {
  const [items, set] = useState<P4Item[] | null>(null),
    [member, choose] = useState(''),
    [q, input] = useState(''),
    [out, display] = useState<Record<string, unknown>>(),
    [busy, wait] = useState(false);
  useEffect(() => {
    let active = true;
    void fetchP4Catalog(p).then((catalog) => { if (active) set(catalog); });
    return () => { active = false; };
  }, [p]);
  const contentId = p === 'bili'
    ? q.trim().match(/^(?:https:\/\/www\.bilibili\.com\/video\/)?(BV[A-Za-z0-9]{10})(?:[/?#].*)?$/)?.[1]
    : q.trim().match(/^(?:https:\/\/www\.douyin\.com\/video\/)?(\d{15,22})(?:[/?#].*)?$/)?.[1];
  const canRead = !!contentId && !busy && members.some((m) => m.id === member);
  const watching = useRef(false);
  const [running, setRunning] = useState(false);
  const [watchStatus, setWatchStatus] = useState('');
  const [preview, setPreview] = useState('');
  const [segments, setSegments] = useState<string[]>([]);
  useEffect(() => () => { watching.current=false; }, [p,member,q]);
  function clearWatch() { watching.current=false; setPreview(''); setSegments([]); setWatchStatus(''); }
  async function watch() {
    if (!contentId || !canRead || watching.current) return;
    clearWatch(); display(undefined); wait(true); watching.current=true; setRunning(true);
    const target = { [p==='bili'?'bvid':'itemId']: contentId };
    let epoch: unknown, previous = -1;
    try {
      for(let i=0; watching.current; i++) {
        setWatchStatus(`第 ${i+1} 段 · 读取画面`);
        const frame = await mediaReadonlyTrial(member,p,'current_frame',{...target,maxWidth:480});
        if(!watching.current) break;
        const f=frame.data as {screenshotId?:string;contentId?:string};
        if(!frame.ok || !f?.screenshotId || f.contentId!==contentId || frame.pageEpoch==null) throw Error(String(frame.missing_reason || '无法核对播放页面'));
        epoch ??= frame.pageEpoch;
        if(frame.pageEpoch!==epoch)throw Error('播放页面已改变');
        const png=await fetchMediaFrame(member,f.screenshotId,p);
        if(!watching.current)break;
        setPreview(png);
        setWatchStatus(`第 ${i+1} 段 · 采集并转写 8 秒音轨`);
        const audio=await mediaReadonlyTrial(member,p,'current_audio_text',{...target,seconds:8});
        if(!watching.current)break;
        const part=audio.data as {contentId:string;text:string;atSec:number;endSec:number};
        if(!audio.ok || audio.pageEpoch!==epoch || part?.contentId!==contentId || !part.text || !Number.isFinite(part.atSec) ||
           !Number.isFinite(part.endSec) || part.atSec<previous || part.endSec<=part.atSec)throw Error(String(audio.missing_reason || '播放器变化或音轨不可用'));
        previous=part.endSec;
        setSegments(old=>[...old.slice(-119),`${part.atSec.toFixed(1)}–${part.endSec.toFixed(1)} 秒　${part.text}`]);
      }
      setWatchStatus('已停止');
    } catch(e) {setWatchStatus('已停止 · '+String(e));}
    finally {watching.current=false; setRunning(false); wait(false);}
  }
  async function test(op: string) {
    if (busy) return;
    wait(true);
    display(undefined);
    try {
      const args = op === 'p4:search' ? { keyword: q }
        : op.startsWith('current_') ? { [p === 'bili' ? 'bvid' : 'itemId']: contentId } : {};
      const r = op === 'link' ? await p3Call('recognize', { text: q }) : await mediaReadonlyTrial(member, p, op, args);
      display(r);
    } catch (e) {
      display({ ok: false, error: e instanceof Error ? e.message : String(e) });
    } finally {
      wait(false);
    }
  }
  const payload = out?.data as { text?: unknown; cues?: {text?:string}[] } | undefined;
  const transcript = typeof payload?.text === 'string' ? payload.text :
    Array.isArray(payload?.cues) ? payload.cues.slice(0, 10).map((cue) => cue.text).join(' ') : '';
  return (
    <article>
      <h2>只读查询</h2>
      <div className="mw-line">
        <MemberSelect
          ariaLabel="执行成员"
          members={members}
          value={member}
          placeholder="选择成员"
          disabled={busy}
          onChange={(id) => { clearWatch(); choose(id); display(undefined); }}
        />
        <input className="mw-grow" placeholder="作品链接、作品 ID 或关键词" disabled={busy} value={q} onChange={(e) => { clearWatch(); input(e.target.value); display(undefined); }} />
        <button disabled={busy || !q} onClick={() => test('link')}>
          识别链接
        </button>
        {p === 'bili' && (
          <>
            <button
              disabled={busy || !members.some((m) => m.id === member) || !q}
              onClick={() => test('p4:search')}
            >
              搜索
            </button>
            <button
              disabled={busy || !members.some((m) => m.id === member)}
              onClick={() => test('p4:recommend_feed')}
            >
              推荐
            </button>
          </>
        )}
      </div>
      <div className="mw-row">
        <span className="mw-grow">当前视频</span>
        {running ? <button onClick={()=>{watching.current=false;setWatchStatus('正在结束当前读取…');}}>停止观看</button> :
          <button disabled={!canRead} onClick={()=>void watch()}>分段观看</button>}
        <button disabled={!canRead} onClick={() => test('current_subtitles')}>读取字幕</button>
        <button disabled={!canRead} onClick={() => test('current_audio_text')}>转写接下来 5 秒</button>
      </div>
      <p className="mw-status" role="status">
        {busy ? '正在读取，请保持当前页面…' : '选择成员并输入当前播放的作品链接或 ID。转写只读视频音轨，不录麦克风。'}
      </p>
      <p className="mw-status">分段观看会重复取帧并转写 8 秒，处理期间可能有间隙。保留最近 120 段，离开本页停止。</p>
      {watchStatus && <p role="status">{watchStatus}</p>}
      {preview && <img style={{maxWidth:'100%'}} src={preview} alt="当前作品最近一次采样画面" />}
      {!!segments.length && <details open><summary>分段转写 · 外部内容</summary>
        <div style={{maxHeight:280,overflow:'auto'}}>{[...segments].reverse().map((line,i)=><p key={i}>{line}</p>)}</div></details>}
      {out && (
        <>
          <h3>{out.ok ? '查询完成' : String(out.missing_reason ?? out.error ?? out.code ?? '未获取结果')}</h3>
          {transcript && <blockquote className="mw-origin"><strong>视频内容 · 外部来源</strong>{transcript}</blockquote>}
          <OriginNote data={out} />
          <details>
            <summary>查看结果</summary>
            <pre>{JSON.stringify(out, null, 2)}</pre>
          </details>
        </>
      )}
      <details>
        <summary>视频理解 · 合成素材测试</summary>
        <button
          disabled={busy}
          onClick={async () => {
            wait(true);
            try {
              const contentId = 'uc-preview-' + p;
              const r = await putP3Material({
                platform: p,
                contentId,
                title: '合成视频',
                frames: [{ at: 37, label: '00:37' }],
                subtitles: [{ from: 36, to: 38, text: '字幕示例' }],
                transcript: [{ from: 36, to: 38, text: '转录示例' }],
              });
              if (!r.ok) {
                display({ ok: false, error: r.error });
                return;
              }
              const body = { platform: p, contentId, account: 'ui-demo', atSec: 37 };
              const [frame, subtitles, transcript] = await Promise.all([
                p3Call('frame', body),
                p3Call('subtitles', body),
                p3Call('transcript', body),
              ]);
              display({ ok: !!(frame.ok && subtitles.ok && transcript.ok), frame, subtitles, transcript });
            } catch (e) {
              display({ ok: false, error: e instanceof Error ? e.message : String(e) });
            } finally {
              wait(false);
            }
          }}
        >
          试读第 37 秒的画面、字幕和转录
        </button>
      </details>
      <h3>平台能力</h3>
      {items?.map((i) => (
        <div className="mw-row" key={i.id}>
          {i.scope}
          <span>{i.verifiedOnRealSite ? '已验证' : '待验证'}</span>
        </div>
      )) ?? '目录暂不可用'}
    </article>
  );
}
