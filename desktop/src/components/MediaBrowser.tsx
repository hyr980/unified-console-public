import { useLayoutEffect, useRef, useState } from 'react';
import { ArrowLeft, Home, Volume2, VolumeX, ShieldCheck, RotateCw, Hand, Play, Pause } from 'lucide-react';
import {
  invokeMediaSetBounds,
  invokeMediaMute,
  invokeMediaNavigate,
  probeMediaAccount,
  mediaInstanceAction,
  type MediaConfirmAccountResult,
} from '../api/client';
import {
  collectNativeOverlays,
  overlaySignature,
  type NativeOverlayRect,
} from '../utils/nativeOverlays';
export type Platform = 'bili' | 'douyin';
export function check<T extends { ok?: boolean; error?: string; code?: string }>(r: T): T {
  if (!r.ok) throw Error(r.error || r.code || '操作失败');
  return r;
}

// Serialize native bounds across unmount/reopen. Only the newest placement is useful.
let chain = Promise.resolve();
const version = { bili: 0, douyin: 0 };
function place(
  p: Platform,
  bounds: { x: number; y: number; width: number; height: number } | null = null,
  overlays: NativeOverlayRect[] = [],
) {
  const n = ++version[p];
  chain = chain.then(async () => {
    if (n === version[p]) {
      if (!bounds || bounds.width < 24 || bounds.height < 24) {
        await invokeMediaSetBounds(p, false, 0, 0, 0, 0, []);
      } else {
        await invokeMediaSetBounds(p, true, bounds.x, bounds.y, bounds.width, bounds.height, overlays);
      }
    }
  });
}
export function MediaBrowser({
  p,
  url,
  blocked,
  human,
  busy,
  paused,
  close,
  open,
  run,
  pause,
  alive,
}: {
  p: Platform;
  url: string;
  blocked: boolean;
  human: boolean;
  busy: boolean;
  paused: boolean;
  alive: boolean;
  close: () => void;
  open: (p: Platform) => void;
  run: (job: () => Promise<void>) => void;
  pause: () => void;
}) {
  const slot = useRef<HTMLDivElement>(null);
  const [muted, mute] = useState(true);
  const [probe, setProbe] = useState<{ accountId?: string; name?: string }>();
  const [switchInfo, setSwitchInfo] = useState<Partial<MediaConfirmAccountResult>>();
  const [draft, edit] = useState<string>();
  const home = p === 'bili' ? 'https://www.bilibili.com/' : 'https://www.douyin.com/user/self';
  useLayoutEffect(() => {
    const node = slot.current!;
    let last = '',
      frame = 0;
    function sync() {
      if (blocked || !alive || document.hidden) {
        if (last !== 'hidden') {
          last = 'hidden';
          place(p, null, []);
        }
        return;
      }
      const r = node.getBoundingClientRect();
      const bounds = { x: r.left, y: r.top, width: r.width, height: r.height };
      const overlays = collectNativeOverlays(r);
      const sig = overlaySignature(bounds, overlays);
      if (last !== sig) {
        last = sig;
        place(p, bounds, overlays);
      }
      if (performance.now() < until) frame = requestAnimationFrame(sync);
    }
    let until = 0;
    function reset() {
      until = performance.now() + 420;
      cancelAnimationFrame(frame);
      sync();
    }
    const resize = new ResizeObserver(reset);
    resize.observe(node);
    const mutations = new MutationObserver(reset);
    mutations.observe(document.body, { childList: true, subtree: true });
    window.addEventListener('resize', reset);
    document.addEventListener('contextmenu', reset);
    window.addEventListener('pointerdown', reset);
    window.addEventListener('keydown', reset);
    reset();
    document.addEventListener('visibilitychange', reset);
    return () => {
      cancelAnimationFrame(frame);
      resize.disconnect();
      mutations.disconnect();
      window.removeEventListener('resize', reset);
      document.removeEventListener('contextmenu', reset);
      window.removeEventListener('pointerdown', reset);
      window.removeEventListener('keydown', reset);
      document.removeEventListener('visibilitychange', reset);
      place(p, null, []);
    };
  }, [blocked, p, alive]);
  useLayoutEffect(
    () => () => {
      void invokeMediaMute(p, true);
    },
    [p],
  );
  const navigate = (target: string) =>
    run(async () => {
      const raw = target.trim();
      const withScheme = /^https?:\/\//i.test(raw) ? raw : `https://${raw}`;
      const u = new URL(withScheme);
      if (u.protocol !== 'https:' || u.username || u.password) throw Error('请使用平台 HTTPS 地址');
      check(await invokeMediaNavigate(p, u.href));
      edit(undefined);
      setProbe(undefined);
    });
  return (
    <div className="mw-browser">
      <div className="glass-island mw-bar">
        <button onClick={close}>
          <ArrowLeft />
          返回账号
        </button>
        {(['bili', 'douyin'] as const).map((k) => (
          <button key={k} disabled={busy} aria-pressed={p === k} onClick={() => open(k)}>
            {k === 'bili' ? 'B 站' : '抖音'}
          </button>
        ))}
        <button disabled={busy} title={p === 'bili' ? '首页' : '本人页'} onClick={() => navigate(home)}>
          <Home />
        </button>
        <form
          className="mw-grow"
          onSubmit={(e) => {
            e.preventDefault();
            navigate(draft ?? url);
          }}
        >
          <input
            aria-label="网页地址"
            value={draft ?? url}
            onChange={(e) => edit(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Escape') edit(undefined);
            }}
          />
        </form>
        <button disabled={busy} title="重新打开当前地址" onClick={() => navigate(url || home)}>
          <RotateCw />
        </button>
        <button
          disabled={busy}
          title={muted ? '取消静音' : '静音'}
          onClick={() =>
            run(async () => {
              check(await invokeMediaMute(p, !muted));
              mute(!muted);
            })
          }
        >
          {muted ? <VolumeX /> : <Volume2 />}
        </button>
      </div>
      <div className="mw-slot" ref={slot}>
        {!alive && (
          <button disabled={busy} onClick={() => open(p)}>
            重新连接
          </button>
        )}
      </div>
      {switchInfo && (
        <div className="glass-island mw-bar mw-switch-note" role="status">
          <strong>登录账号已变化：{switchInfo.previousAccount ?? '未确认'} → {switchInfo.account ?? '待识别'}</strong>
          <span className="mw-status mw-grow">
            已重新确认并作废旧待发任务 {switchInfo.invalidated?.pendingTasks ?? 0}、审批 {switchInfo.invalidated?.approvals ?? 0}、会话 {switchInfo.invalidated?.sessions ?? 0}{!!switchInfo.invalidated?.creationApprovals && '、需重新审批的投稿 ' + switchInfo.invalidated.creationApprovals}。
          </span>
          <button onClick={() => setSwitchInfo(undefined)}>知道了</button>
        </div>
      )}
      <div className="glass-island mw-bar">
        {probe ? (
          <>
            <strong>
              {probe.name} · {probe.accountId}
            </strong>
            <button
              disabled={busy}
              onClick={() =>
                run(async () => {
                  const current = check(await probeMediaAccount(p));
                  if (current.accountId !== probe.accountId) throw Error('账号已变化，请重新识别');
                  const r = check(await mediaInstanceAction(p, 'confirm_account')) as MediaConfirmAccountResult;
                  if (r.changed) {
                    setSwitchInfo({
                      previousAccount: r.previousAccount,
                      account: r.account ?? r.accountId ?? current.accountId,
                      invalidated: r.invalidated,
                    });
                  }
                  setProbe(undefined);
                })
              }
            >
              确认绑定
            </button>
            <button onClick={() => setProbe(undefined)}>取消</button>
          </>
        ) : (
          <button
            disabled={busy}
            onClick={() =>
              run(async () => {
                const r = check(await probeMediaAccount(p));
                if (!r.accountId) throw Error('尚未识别账号');
                setProbe(r);
              })
            }
          >
            <ShieldCheck />
            识别账号
          </button>
        )}
        <span className="mw-grow" />
        <button disabled={busy} onClick={pause}>
          {paused ? <Play /> : <Pause />}
          {paused ? '恢复自动化' : '暂停自动化'}
        </button>
        <button
          className="mw-primary"
          disabled={busy}
          onClick={() =>
            run(async () => {
              check(await mediaInstanceAction(p, human ? 'give_back' : 'takeover'));
            })
          }
        >
          <Hand />
          {human ? '归还控制' : '接管浏览器'}
        </button>
      </div>
    </div>
  );
}
