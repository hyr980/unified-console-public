import { useState } from 'react';
import { CheckCircle2, Lock, QrCode, RefreshCw, ShieldAlert, X } from 'lucide-react';
import {
  runDouyinDoctor,
  saveBiliConfig,
  saveDouyinConfig,
  startBiliQrLogin,
  startDouyinQrAuth,
} from '../api/client';
import type { MediaState } from '../api/types';

interface MediaPageProps {
  navCollapsed: boolean;
  media: MediaState;
  onUpdateMedia: (next: MediaState) => void;
  onNotify: (msg: string) => void;
}

export function MediaPage({ navCollapsed, media, onUpdateMedia, onNotify }: MediaPageProps) {
  const [qrModal, setQrModal] = useState<'bili' | 'douyin' | null>(null);
  const [qrImageUrl, setQrImageUrl] = useState<string | null>(null);
  const [qrHint, setQrHint] = useState<string>('等待扫码 · 有效期 120s');
  const [confirmGuard, setConfirmGuard] = useState<'write' | 'avatar' | null>(null);
  const [cliStatus, setCliStatus] = useState<string | null>(null);

  async function openQrModal(kind: 'bili' | 'douyin') {
    setQrModal(kind);
    setQrImageUrl(null);
    setQrHint('正在请求二维码…');
    if (kind === 'bili') {
      const res = await startBiliQrLogin();
      setQrHint(res.ok ? '请用 B 站 App 扫码确认' : res.error || 'B 站服务离线，无法获取二维码');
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

  async function toggleBili(field: 'dmWatch' | 'subtitleRead' | 'publicWrite') {
    const nextBili = { ...media.bili, [field]: !media.bili[field] };
    onUpdateMedia({ ...media, bili: nextBili });
    const res = await saveBiliConfig({
      switches: {
        dmWatch: nextBili.dmWatch,
        subtitle: nextBili.subtitleRead,
        write: nextBili.publicWrite,
      },
    });
    onNotify(res.ok ? '已保存 B 站开关' : `B 站开关未落盘：${res.error || '服务离线'}`);
  }

  async function toggleDouyinSwitch(field: keyof MediaState['douyin']['switches']) {
    if (!media.douyin.isolatedEnabled) return;
    const current = media.douyin.switches[field];
    if (!current && (field === 'write' || field === 'avatar')) {
      setConfirmGuard(field);
      return;
    }
    const nextSwitches = { ...media.douyin.switches, [field]: !current };
    onUpdateMedia({
      ...media,
      douyin: {
        ...media.douyin,
        switches: nextSwitches,
      },
    });
    const res = await saveDouyinConfig(nextSwitches);
    onNotify(res.ok ? '已更新抖音功能开关' : `抖音开关未落盘：${res.error || '服务离线'}`);
  }

  async function confirmGuardedSwitch() {
    if (!confirmGuard) return;
    const nextSwitches = { ...media.douyin.switches, [confirmGuard]: true };
    onUpdateMedia({
      ...media,
      douyin: {
        ...media.douyin,
        switches: nextSwitches,
      },
    });
    const res = await saveDouyinConfig(nextSwitches);
    onNotify(
      res.ok
        ? `已带内部凭条开启「${confirmGuard === 'write' ? '对外写入' : 'AI 分身'}」`
        : `开启失败：${res.error || '服务离线'}`,
    );
    setConfirmGuard(null);
  }

  const leftOffset = navCollapsed ? 96 : 244;

  return (
    <div
      style={{
        position: 'fixed',
        top: 16,
        bottom: 16,
        left: leftOffset,
        right: 16,
        zIndex: 10,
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
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
              <span style={{ fontSize: 16, fontWeight: 600 }}>B 站</span>
              <span className={`status-dot ${media.bili.loggedIn ? 'online' : ''}`} />
              <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {media.bili.loggedIn ? '已登录' : '未登录'}
              </span>
            </div>
            <button
              className="ghost-btn danger"
              onClick={() => {
                onUpdateMedia({
                  ...media,
                  bili: { ...media.bili, loggedIn: !media.bili.loggedIn },
                });
                onNotify(media.bili.loggedIn ? '已退出 B 站账号' : '已恢复登录态');
              }}
            >
              {media.bili.loggedIn ? '退出' : '登录'}
            </button>
          </div>

          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              gap: 12,
              padding: '10px 12px',
              borderRadius: 14,
              background: 'rgba(255,255,255,0.035)',
              border: '1px solid var(--hairline)',
            }}
          >
            <div
              style={{
                width: 34,
                height: 34,
                borderRadius: '50%',
                background: 'rgba(255,255,255,0.1)',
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
                {media.bili.loggedIn ? `UID ${media.bili.uid}` : '等待扫码'}
              </div>
            </div>
          </div>

          <div className="hairline" />

          <div style={{ display: 'flex', flexDirection: 'column', gap: 13 }}>
            {[
              { key: 'dmWatch' as const, label: '私信看守', val: media.bili.dmWatch },
              { key: 'subtitleRead' as const, label: '字幕与视频读取', val: media.bili.subtitleRead },
              { key: 'publicWrite' as const, label: '对外回复与评论', val: media.bili.publicWrite },
            ].map((row) => (
              <div key={row.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ fontSize: 13.5 }}>{row.label}</span>
                <button
                  className="toggle-switch"
                  data-checked={row.val}
                  onClick={() => toggleBili(row.key)}
                />
              </div>
            ))}
          </div>

          <div style={{ marginTop: 'auto', paddingTop: 6, display: 'flex', gap: 8 }}>
            <button className="ghost-btn" onClick={() => onNotify('B 站登录态正常')}>
              <RefreshCw size={13} />
              刷新状态
            </button>
            <button className="ghost-btn" onClick={() => void openQrModal('bili')}>
              <QrCode size={13} />
              扫码重登
            </button>
          </div>
        </section>

        {/* Card 2: Douyin */}
        <section className="glass-island enter-right" style={{ padding: 22, display: 'flex', flexDirection: 'column', gap: 16, animationDelay: '0.04s' }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
              <span style={{ fontSize: 16, fontWeight: 600 }}>抖音</span>
              <span className={`status-dot ${media.douyin.isolatedEnabled ? 'online' : ''}`} />
              <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                {media.douyin.isolatedEnabled ? '运行中' : '已隔离停用'}
              </span>
            </div>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
              <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>隔离启用</span>
              <button
                className="toggle-switch"
                data-checked={media.douyin.isolatedEnabled}
                onClick={() => {
                  const next = !media.douyin.isolatedEnabled;
                  onUpdateMedia({ ...media, douyin: { ...media.douyin, isolatedEnabled: next } });
                  onNotify(next ? '已启用抖音隔离服务' : '已恢复抖音隔离停用');
                }}
              />
            </div>
          </div>

          <div
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '10px 12px',
              borderRadius: 14,
              background: 'rgba(255,255,255,0.035)',
              border: '1px solid var(--hairline)',
            }}
          >
            <span style={{ fontSize: 13, color: 'var(--text-secondary)' }}>
              {media.douyin.authorized ? `已授权 · ${media.douyin.nick}` : '未授权 · DPAPI 加密隔离'}
            </span>
            <button className="ghost-btn" onClick={() => void openQrModal('douyin')}>
              <QrCode size={13} />
              扫码授权
            </button>
          </div>

          <div className="hairline" />

          <div
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 12,
              opacity: media.douyin.isolatedEnabled ? 1 : 0.52,
              transition: 'opacity 0.2s ease',
            }}
          >
            {(
              [
                { key: 'enabled', label: '服务启用', guarded: false },
                { key: 'login', label: '扫码登录', guarded: false },
                { key: 'read', label: '数据读取', guarded: false },
                { key: 'write', label: '对外写入', guarded: true },
                { key: 'avatar', label: 'AI 分身', guarded: true },
              ] as const
            ).map((row) => (
              <div key={row.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 13.5 }}>
                  <span>{row.label}</span>
                  {row.guarded && <Lock size={12} color="var(--accent-amber)" />}
                </span>
                <button
                  className="toggle-switch"
                  data-checked={media.douyin.switches[row.key]}
                  onClick={() => toggleDouyinSwitch(row.key)}
                />
              </div>
            ))}
          </div>

          <div style={{ marginTop: 'auto', paddingTop: 6, display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
            <button
              className="ghost-btn"
              onClick={async () => {
                setCliStatus('正在自检…');
                const res = await runDouyinDoctor();
                setCliStatus(res.summary);
                onNotify(res.summary);
              }}
            >
              CLI 自检
            </button>
            {cliStatus && (
              <span className="mono" style={{ fontSize: 11, color: 'var(--accent-green)', display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                <CheckCircle2 size={12} />
                {cliStatus}
              </span>
            )}
          </div>
        </section>
      </div>

      {/* Centered Compact Frosted QR Modal */}
      {qrModal && (
        <div
          onClick={() => setQrModal(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'rgba(6, 8, 12, 0.56)',
            backdropFilter: 'blur(6px)',
            zIndex: 70,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 320, padding: 22, display: 'flex', flexDirection: 'column', alignItems: 'center', gap: 14 }}
          >
            <div style={{ width: '100%', display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
              <span style={{ fontWeight: 600 }}>{qrModal === 'bili' ? 'B 站扫码登录' : '抖音扫码授权'}</span>
              <button className="icon-btn" onClick={() => setQrModal(null)}>
                <X size={15} />
              </button>
            </div>
            <div
              style={{
                width: 184,
                height: 184,
                borderRadius: 16,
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
      {confirmGuard && (
        <div
          onClick={() => setConfirmGuard(null)}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'rgba(6, 8, 12, 0.52)',
            backdropFilter: 'blur(4px)',
            zIndex: 70,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
          }}
        >
          <div
            className="glass-island-strong"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 340, padding: 20, display: 'flex', flexDirection: 'column', gap: 14 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, color: 'var(--accent-amber)', fontWeight: 600 }}>
              <ShieldAlert size={16} />
              <span>需内部凭条确认</span>
            </div>
            <div style={{ fontSize: 13, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
              开启抖音「{confirmGuard === 'write' ? '对外写入' : 'AI 分身'}」将携带 `x-console-internal` 凭条生效，是否确认？
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button className="ghost-btn" onClick={() => setConfirmGuard(null)}>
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
