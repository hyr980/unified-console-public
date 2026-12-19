import { useCallback, useEffect, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import { CheckCircle2, Lock, QrCode, RefreshCw, ShieldAlert, X } from 'lucide-react';
import {
  fetchMediaState,
  runDouyinDoctor,
  saveBiliConfig,
  saveDouyinConfig,
  setMediaService,
  startBiliQrLogin,
  startDouyinQrAuth,
} from '../api/client';
import type { MediaState, ServiceStatusItem } from '../api/types';

interface MediaPageProps {
  navCollapsed: boolean;
  media: MediaState;
  services: ServiceStatusItem[];
  onRefreshServices: () => Promise<void>;
  onUpdateMedia: (next: MediaState) => void;
  onNotify: (msg: string) => void;
}

/** B 站可切换的开关：就是后端 settings.rs 认的那六个顶层键。 */
type BiliSwitchKey = 'enabled' | 'recommend' | 'search' | 'watch' | 'im';

// ⚠️ 2026-12-10：原来的 HIT_AREA_CSS（`.hit-40` 局部注入）已归并到 global.css，
//    MediaPage / LogsPage / GitPanels 三处不再各写一份。这里删掉注入，className 照用。

export function MediaPage({ navCollapsed, media, services, onRefreshServices, onUpdateMedia, onNotify }: MediaPageProps) {
  const [mediaBusy, setMediaBusy] = useState<'bili' | 'douyin' | null>(null);
  const mediaBusyRef = useRef(false);
  const bili = services.find((svc) => svc.id === 'bili');
  const douyin = services.find((svc) => svc.id === 'douyin');
  const controlReady = services.some((svc) => svc.id === 'control' && svc.phase === 'ready');
  const biliReady = bili?.enabled !== false && bili?.phase === 'ready';
  const douyinReady = douyin?.enabled !== false && douyin?.phase === 'ready';

  async function toggleMedia(id: 'bili' | 'douyin') {
    if (mediaBusyRef.current) return;
    const name = id === 'bili' ? 'B 站后端' : '抖音 CLI';
    const enabled = !(id === 'bili' ? bili?.enabled : douyin?.enabled);
    mediaBusyRef.current = true;
    setMediaBusy(id);
    try {
      const result = await setMediaService(id, enabled);
      await onRefreshServices();
      onNotify(result.ok
        ? `${name}${enabled ? '已启动' : '已停止'}`
        : `${name}操作失败：${result.error ?? '请检查控制面'}`);
    } finally {
      mediaBusyRef.current = false;
      setMediaBusy(null);
    }
  }

  function serviceSwitch(id: 'bili' | 'douyin', svc: ServiceStatusItem | undefined) {
    const label = id === 'bili' ? 'B 站后端' : '抖音 CLI';
    const status = mediaBusy === id ? '正在切换…' : svc?.enabled
      ? (svc.phase === 'ready' ? '运行中' : svc.phase === 'error' ? '启动失败' : '等待就绪')
      : '未启用';
    return (
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
        <span>{label} <small style={{ color: 'var(--text-muted)' }}>{status}</small></span>
        <button type="button" className="toggle-switch" role="switch"
          aria-label={label} aria-checked={Boolean(svc?.enabled)} data-checked={Boolean(svc?.enabled)}
          disabled={!controlReady || mediaBusy !== null} onClick={() => void toggleMedia(id)}
        />
      </div>
    );
  }
  const [qrModal, setQrModal] = useState<'bili' | 'douyin' | null>(null);
  const [qrImageUrl, setQrImageUrl] = useState<string | null>(null);
  const [qrHint, setQrHint] = useState<string>('等待扫码 · 有效期 120s');
  const [confirmGuard, setConfirmGuard] = useState<'write' | 'avatar' | null>(null);
  const qrPresence = usePresence(qrModal, 170);
  const guardPresence = usePresence(confirmGuard, 170);
  const [cliStatus, setCliStatus] = useState<{ summary: string; ok?: boolean } | null>(null);
  // ⚠️ 2026-12-09：真刷新媒体态（「刷新状态」按钮原先不请求后端）
  const [refreshing, setRefreshing] = useState(false);

  async function refreshMediaState() {
    if (refreshing) return;
    setRefreshing(true);
    try {
      const res = await fetchMediaState();
      if (!res.live) {
        onNotify('刷新失败：B 站与抖音后端都没连上');
        return;
      }
      const cur = mediaRef.current;
      onUpdateMedia({
        bili: res.media.bili ? { ...cur.bili, ...res.media.bili } : cur.bili,
        douyin: res.media.douyin ? { ...cur.douyin, ...res.media.douyin } : cur.douyin,
      });
      onNotify(
        `已刷新：B 站${res.media.bili?.loggedIn ? '已登录' : '未登录'} · 抖音${
          res.media.douyin?.isolatedEnabled ? '运行中' : '已隔离'
        }`,
      );
    } finally {
      setRefreshing(false);
    }
  }

  // 弹窗焦点管理：记录触发元素，关闭后把焦点还回去；初始焦点落在关闭/取消按钮上。
  const qrTriggerRef = useRef<HTMLElement | null>(null);
  const guardTriggerRef = useRef<HTMLElement | null>(null);
  const qrCloseRef = useRef<HTMLButtonElement | null>(null);
  const guardCancelRef = useRef<HTMLButtonElement | null>(null);

  const restoreFocus = useCallback((el: HTMLElement | null) => {
    if (!el) return;
    // 弹窗卸载发生在这次更新之后（keydown 是原生监听，更新可能异步提交），所以等下一帧再还焦点。
    window.requestAnimationFrame(() => {
      if (el.isConnected) el.focus();
    });
  }, []);

  const closeQrModal = useCallback(() => {
    setQrModal(null);
    restoreFocus(qrTriggerRef.current);
    qrTriggerRef.current = null;
  }, [restoreFocus]);

  const closeConfirmGuard = useCallback(() => {
    setConfirmGuard(null);
    restoreFocus(guardTriggerRef.current);
    guardTriggerRef.current = null;
  }, [restoreFocus]);

  // Esc 关闭（写法同 MemoryPage.tsx 的 activeReaderNode 监听）
  useEffect(() => {
    if (!qrModal && !confirmGuard) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      if (confirmGuard) closeConfirmGuard();
      else closeQrModal();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [qrModal, confirmGuard, closeConfirmGuard, closeQrModal]);

  // 初始焦点
  useEffect(() => {
    if (qrModal) qrCloseRef.current?.focus();
  }, [qrModal]);

  useEffect(() => {
    if (confirmGuard) guardCancelRef.current?.focus();
  }, [confirmGuard]);

  async function openQrModal(kind: 'bili' | 'douyin') {
    // 弹窗里「刷新二维码」会再次调用本函数，不能把触发元素覆盖成弹窗内的按钮。
    if (!qrModal) qrTriggerRef.current = document.activeElement as HTMLElement | null;
    setQrModal(kind);
    setQrImageUrl(null);
    setQrHint('正在请求二维码…');
    if (kind === 'bili') {
      const res = await startBiliQrLogin();
      if (res.ok && res.qrDataUrl) {
        setQrImageUrl(res.qrDataUrl);
        setQrHint('请用 B 站 App 扫码确认');
      } else {
        setQrHint(res.error || 'B 站服务离线，无法获取二维码');
      }
    } else {
      const res = await startDouyinQrAuth();
      if (res.ok && res.qrDataUrl) {
        setQrImageUrl(res.qrDataUrl);
        setQrHint('请用抖音 App 扫码授权');
      } else {
        setQrHint(res.error || '抖音服务离线，无法获取二维码');
      }
    }
  }

  // ⚠️ 2026-12-09 修：开关保存改成「串行 + 失败回滚」。
  // ① 原先两个 toggle 都基于同一份 `media` 快照算 nextBili/nextSwitches，
  //    而 saveBiliConfig/saveDouyinConfig 是**整包提交** ⇒ 快速连点两个开关时，
  //    第二次提交里没有第一次的改动，第一次那个开关被后端覆盖回旧值。
  //    现在用 mediaRef 读最新值，并把提交排进串行队列。
  // ② 原先失败只弹「未落盘」，UI 停在乐观值不回滚 ⇒ 界面显示开了、后端其实是关的，
  //    而媒体态只在全量 hydrate 时刷新，这个不一致会一直留着。
  const mediaRef = useRef(media);
  mediaRef.current = media;
  const queueRef = useRef<Promise<unknown>>(Promise.resolve());

  function enqueue<T>(job: () => Promise<T>): Promise<T> {
    const run = queueRef.current.then(job, job);
    queueRef.current = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  /**
   * ⚠️ 2026-12-09 修：写后端认的六个顶层键，不再发 `{switches:{...}}`。
   * 后端 settings.rs::save_config 只认 enabled/recommend/search/watch/im/login，
   * 未知键直接 `ok:false`「没有这些开关」—— 原先这三个开关从来没存成功过。
   */
  async function toggleBili(field: BiliSwitchKey) {
    return enqueue(async () => {
      // 进队列后再读最新值，避免用排队的旧快照
      const cur = mediaRef.current;
      const prevBili = cur.bili;
      const nextBili = { ...cur.bili, [field]: !cur.bili[field] };
      onUpdateMedia({ ...cur, bili: nextBili });
      const res = await saveBiliConfig({ [field]: nextBili[field] });
      if (!res.ok) {
        // 失败回滚到这次改动前的值，不让界面骗人
        const now = mediaRef.current;
        onUpdateMedia({ ...now, bili: prevBili });
        onNotify(`B 站开关未落盘，已恢复原值：${res.error || '服务离线'}`);
        return;
      }
      onNotify('已保存 B 站开关');
    });
  }

  async function toggleDouyinSwitch(field: keyof MediaState['douyin']['switches']) {
    if (!douyinReady) return;
    const current = media.douyin.switches[field];
    if (!current && (field === 'write' || field === 'avatar')) {
      guardTriggerRef.current = document.activeElement as HTMLElement | null;
      setConfirmGuard(field);
      return;
    }
    return enqueue(async () => {
      const cur = mediaRef.current;
      const prevSwitches = cur.douyin.switches;
      const nextSwitches = { ...cur.douyin.switches, [field]: !cur.douyin.switches[field] };
      onUpdateMedia({
        ...cur,
        douyin: {
          ...cur.douyin,
          switches: nextSwitches,
        },
      });
      const res = await saveDouyinConfig(nextSwitches);
      if (!res.ok) {
        const now = mediaRef.current;
        onUpdateMedia({ ...now, douyin: { ...now.douyin, switches: prevSwitches } });
        onNotify(`抖音开关未落盘，已恢复原值：${res.error || '服务离线'}`);
        return;
      }
      onNotify('已更新抖音功能开关');
    });
  }

  async function confirmGuardedSwitch() {
    if (!confirmGuard) return;
    const field = confirmGuard;
    closeConfirmGuard();
    return enqueue(async () => {
      const cur = mediaRef.current;
      const prevSwitches = cur.douyin.switches;
      const nextSwitches = { ...cur.douyin.switches, [field]: true };
      onUpdateMedia({
        ...cur,
        douyin: {
          ...cur.douyin,
          switches: nextSwitches,
        },
      });
      const res = await saveDouyinConfig(nextSwitches);
      if (!res.ok) {
        const now = mediaRef.current;
        onUpdateMedia({ ...now, douyin: { ...now.douyin, switches: prevSwitches } });
        onNotify(`开启失败，已恢复原值：${res.error || '服务离线'}`);
        return;
      }
      onNotify(`已带内部凭条开启「${field === 'write' ? '对外写入' : 'AI 分身'}」`);
    });
  }

  const leftOffset = navCollapsed ? 96 : 244;

  return (
    <div
      style={{
        position: 'fixed',
        top: 48,
        bottom: 16,
        left: leftOffset,
        right: 16,
        zIndex: 'var(--z-page)',
        display: 'grid',
        placeItems: 'center',
        padding: 16,
        pointerEvents: 'none',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      <div
        style={{
          width: 'min(840px, 100%)',
          display: 'grid',
          gridTemplateColumns: 'repeat(2, minmax(0, 1fr))',
          gap: 20,
          pointerEvents: 'auto',
        }}
      >
        {/* Card 1: Bilibili */}
        <section className="glass-island enter-left" style={{ padding: 22, display: 'flex', flexDirection: 'column', gap: 16 }}>
          {serviceSwitch('bili', bili)}
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
              <span style={{ fontSize: 16, fontWeight: 600 }}>B 站账号</span>
              <span className={`status-dot ${media.bili.loggedIn ? 'online' : ''}`} />
              <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {!biliReady ? '服务未启动' : media.bili.loggedIn ? '已登录' : '未登录'}
              </span>
            </div>
            {/* ⚠️ 2026-12-09 修：这个按钮原先只翻转本地 state、**不调任何后端**，
                却提示「已退出 B 站账号」—— 纯假装。实测 console-bili 的路由表里
                只有 /api/login/qr 和 /api/login/poll，**没有登出接口**，登录态只能
                靠扫码重新获取。所以登录态一律以后端为准：登录走扫码弹窗，
                「退出」不提供假按钮，改为说明。
                ⚠️ 2026-12-11 复审（M1）：单独的 `login` 开关已经从界面撤掉，
                这里也不再拿它当禁用条件 —— 否则历史上关过它的人会永远点不动扫码。
                能不能登录只看「服务就绪 + B 站功能总开关」。 */}
            <button type="button" className="ghost-btn" disabled={!biliReady || !media.bili.enabled} onClick={() => void openQrModal('bili')}>
              <QrCode size={14} strokeWidth={1.8} aria-hidden />
              {media.bili.loggedIn ? '切换账号' : '扫码登录'}
            </button>
          </div>

          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 12,
              padding: '10px 12px',
              borderRadius: 'var(--radius-control)',
              background: 'var(--surface-subtle)',
              border: '1px solid var(--hairline)',
            }}
          >
            <div
              style={{
                width: 34,
                height: 34,
                borderRadius: '50%',
                background: 'var(--surface-avatar)',
                display: 'grid',
                placeItems: 'center',
                fontWeight: 600,
              }}
            >
              B
            </div>
            <div>
              <div style={{ fontSize: 13.5, fontWeight: 500 }}>{media.bili.loggedIn ? media.bili.nick : '未绑定账号'}</div>
              <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                {media.bili.loggedIn && media.bili.uid ? `UID ${media.bili.uid}` : null}
              </div>
            </div>
          </div>

          <div className="hairline" />

          <div style={{ display: 'flex', flexDirection: 'column', gap: 13 }}>
            {(
              [
                { key: 'enabled', label: 'B 站功能总开关' },
                { key: 'im', label: '读私信' },
                { key: 'watch', label: '看视频' },
                { key: 'search', label: '搜索视频' },
                { key: 'recommend', label: '首页推荐' },
              ] as const
            ).map((row) => (
              <div key={row.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <span style={{ fontSize: 13.5 }}>{row.label}</span>
                <button
                  className="toggle-switch"
                  role="switch"
                  aria-checked={media.bili[row.key]}
                  aria-label={row.label}
                  data-checked={media.bili[row.key]}
                  disabled={!biliReady || (row.key !== 'enabled' && !media.bili.enabled)}
                  onClick={() => toggleBili(row.key)}
                />
              </div>
            ))}
          </div>

          <div style={{ marginTop: 'auto', paddingTop: 6, display: 'flex', gap: 8 }}>
            {/* ⚠️ 2026-12-09 修：「刷新状态」原先不请求后端，直接提示「B 站登录态正常」
                —— 无论后端在不在、登录态对不对都这句。现在真去拉一次状态。 */}
            <button
              type="button"
              className="ghost-btn"
              disabled={refreshing || (!biliReady && !douyinReady)}
              aria-busy={refreshing}
              onClick={() => void refreshMediaState()}
            >
              <RefreshCw size={14} strokeWidth={1.8} className={refreshing ? 'uc-spin' : undefined} aria-hidden />
              {refreshing ? '刷新中…' : '刷新状态'}
            </button>

          </div>
        </section>

        {/* Card 2: Douyin */}
        <section className="glass-island enter-right" style={{ padding: 22, display: 'flex', flexDirection: 'column', gap: 16, animationDelay: '0.04s' }}>
          {serviceSwitch('douyin', douyin)}

          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '10px 12px',
              borderRadius: 'var(--radius-control)',
              background: 'var(--surface-subtle)',
              border: '1px solid var(--hairline)',
            }}
          >
            <span style={{ fontSize: 13, color: 'var(--text-secondary)' }}>
              {media.douyin.authorized ? `已授权 · ${media.douyin.nick}` : '未授权'}
            </span>
            <button className="ghost-btn" disabled={!douyinReady || !media.douyin.switches.enabled} onClick={() => void openQrModal('douyin')}>
              <QrCode size={14} strokeWidth={1.8} />
              扫码授权
            </button>
          </div>

          <div className="hairline" />

          <div
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
              opacity: douyinReady ? 1 : 0.52,
              transition: 'opacity 0.2s ease',
            }}
          >
            {(
              [
                { key: 'enabled', label: '抖音功能总开关', guarded: false },
                { key: 'read', label: '数据读取', guarded: false },
                { key: 'write', label: '对外写入', guarded: true },
                { key: 'avatar', label: 'AI 分身', guarded: true },
              ] as const
            ).map((row) => (
              <div key={row.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 13.5 }}>
                  <span>{row.label}</span>
                  {row.guarded && <Lock size={14} strokeWidth={1.8} color="var(--accent-amber)" />}
                </span>
                <button
                  className="toggle-switch"
                  role="switch"
                  aria-checked={media.douyin.switches[row.key]}
                  aria-label={row.label}
                  data-checked={media.douyin.switches[row.key]}
                  disabled={!douyinReady}
                  onClick={() => toggleDouyinSwitch(row.key)}
                />
              </div>
            ))}
          </div>

          <div style={{ marginTop: 'auto', paddingTop: 6, display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
            <button
              className="ghost-btn"
              onClick={async () => {
                setCliStatus({ summary: '正在自检…' });
                const res = await runDouyinDoctor();
                setCliStatus(res);
                onNotify(res.summary);
              }}
            >
              CLI 自检
            </button>
            {cliStatus && (
              <span className="mono" style={{ fontSize: 11, color: cliStatus.ok === undefined ? 'var(--text-secondary)' : cliStatus.ok ? 'var(--accent-green)' : 'var(--accent-red)', display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                {cliStatus.ok && <CheckCircle2 size={14} strokeWidth={1.8} />}
                {cliStatus.summary}
              </span>
            )}
          </div>
        </section>
      </div>

      {/* Centered Compact Frosted QR Modal */}
      {qrPresence.present && qrPresence.value && (
        <div
          className="backdrop-in"
          data-closing={qrPresence.closing || undefined}
          onClick={closeQrModal}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            role="dialog"
            aria-modal="true"
            aria-label={qrPresence.value === 'bili' ? 'B 站扫码登录' : '抖音扫码授权'}
            onClick={(e) => e.stopPropagation()}
            style={{ width: 320, padding: 22, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 14 }}
          >
            <div style={{ width: '100%', display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
              <span style={{ fontWeight: 600 }}>{qrPresence.value === 'bili' ? 'B 站扫码登录' : '抖音扫码授权'}</span>
              <button
                ref={qrCloseRef}
                className="icon-btn hit-40"
                aria-label="关闭扫码弹窗"
                onClick={closeQrModal}
              >
                <X size={14} strokeWidth={1.8} />
              </button>
            </div>
            <div
              style={{
                width: 184,
                height: 184,
                borderRadius: 'var(--radius-card)',
                background: '#FFFFFF',
                color: '#0B0D11',
                display: 'grid',
                placeItems: 'center',
              }}
            >
              {qrImageUrl ? (
                <img src={qrImageUrl} alt="扫码授权" style={{ width: 168, height: 168, objectFit: 'contain' }} />
              ) : (
                <QrCode size={124} strokeWidth={1.5} />
              )}
            </div>
            <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-secondary)', textAlign: 'center' }}>
              {qrHint}
            </div>
            <button className="ghost-btn" onClick={() => qrModal && void openQrModal(qrModal)}>
              刷新二维码
            </button>
          </div>
        </div>
      )}

      {/* Guarded High-Risk Switch Confirmation Modal */}
      {guardPresence.present && guardPresence.value && (
        <div
          className="backdrop-in"
          data-closing={guardPresence.closing || undefined}
          onClick={closeConfirmGuard}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(4px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            role="dialog"
            aria-modal="true"
            aria-label="确认开启权限"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 340, padding: 20, display: 'flex', flexDirection: 'column', gap: 14 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, color: 'var(--accent-amber)', fontWeight: 600 }}>
              <ShieldAlert size={14} strokeWidth={1.8} />
              <span>确认开启权限</span>
            </div>
            <div style={{ fontSize: 13, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
              {guardPresence.value === 'write' ? '开启后，抖音工具可以通过当前账号执行写入操作。' : '开启后，抖音工具可以使用当前账号的 AI 分身功能。'}
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button ref={guardCancelRef} className="ghost-btn" onClick={closeConfirmGuard}>
                取消
              </button>
              <button className="primary-btn" onClick={confirmGuardedSwitch}>
                确认开启
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
