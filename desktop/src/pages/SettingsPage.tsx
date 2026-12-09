import { useEffect, useMemo, useRef, useState } from 'react';
import { ChevronDown, ChevronUp, FolderOpen, Mail } from 'lucide-react';
import { openExternalPath, resolveWorkspacePaths } from '../api/client';
import type { AppSettings } from '../api/types';

interface SettingsPageProps {
  navCollapsed: boolean;
  settings: AppSettings;
  liveInstanceId?: string;
  liveDataRoot?: string;
  focusSection?: 'dotWake' | null;
  onClearFocus?: () => void;
  onSaveSettings: (next: AppSettings) => void;
  onThemeChange?: (nextTheme: AppSettings['theme']) => void;
  onOpenQuickStart?: () => void;
  onNotify: (msg: string) => void;
}

export function SettingsPage({
  navCollapsed,
  settings,
  liveInstanceId,
  liveDataRoot,
  focusSection,
  onClearFocus,
  onSaveSettings,
  onThemeChange,
  onOpenQuickStart,
  onNotify,
}: SettingsPageProps) {
  const [draft, setDraft] = useState<AppSettings>(settings);
  const [oauthOpen, setOauthOpen] = useState(false);
  const [highlightDotWake, setHighlightDotWake] = useState(false);
  const [resolvedDirs, setResolvedDirs] = useState<{ dataDir: string; modelsDir: string; logsDir: string }>({
    dataDir: 'local/data',
    modelsDir: 'local/models',
    logsDir: 'local/data/logs',
  });
  const dotWakeRef = useRef<HTMLElement | null>(null);

  useEffect(() => {
    resolveWorkspacePaths().then((p) => {
      if (p) setResolvedDirs({ dataDir: p.dataDir, modelsDir: p.modelsDir, logsDir: p.logsDir });
    });
  }, [settings.dataRoot]);

  useEffect(() => {
    setDraft(settings);
  }, [settings]);

  useEffect(() => {
    if (focusSection === 'dotWake') {
      dotWakeRef.current?.scrollIntoView({ behavior: 'smooth', block: 'center' });
      setHighlightDotWake(true);
      const t = window.setTimeout(() => {
        setHighlightDotWake(false);
        onClearFocus?.();
      }, 1500);
      return () => window.clearTimeout(t);
    }
  }, [focusSection, onClearFocus]);

  const dirty = useMemo(() => JSON.stringify(draft) !== JSON.stringify(settings), [draft, settings]);

  async function openDir(label: string, path: string) {
    const ok = await openExternalPath(path);
    onNotify(ok ? `已打开${label}` : `预览模式：将打开 ${path}`);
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
        overflowY: 'auto',
        padding: '0 6px 84px',
        zIndex: 10,
        display: 'flex',
        justifyContent: 'center',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      <div style={{ width: 'min(760px, 100%)', display: 'flex', flexDirection: 'column', gap: 16 }}>
      {/* Card 1: General & Appearance */}
      <section className="glass-island enter-top" style={{ padding: '18px 22px', display: 'flex', flexDirection: 'column', gap: 14 }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <div style={{ fontSize: 14, fontWeight: 600 }}>常规与外观</div>
          {onOpenQuickStart && (
            <button
              className="ghost-btn"
              onClick={onOpenQuickStart}
              style={{ padding: '5px 12px', fontSize: 12 }}
            >
              快速开始引导
            </button>
          )}
        </div>
        <div className="hairline" />

        <div
          className="mono"
          style={{
            display: 'flex',
            justifyContent: 'space-between',
            gap: 12,
            padding: '7px 11px',
            borderRadius: 10,
            background: 'var(--surface-subtle)',
            border: '1px solid var(--hairline)',
            fontSize: 11,
            color: 'var(--text-secondary)',
          }}
        >
          <span>实例：{liveInstanceId || '未连接'}</span>
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={liveDataRoot || ''}>
            dataRoot：{liveDataRoot || '未连接'}
          </span>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>办公室称呼</span>
          <input
            value={draft.address}
            onChange={(e) => setDraft({ ...draft, address: e.target.value })}
            style={{
              width: 180,
              padding: '6px 11px',
              borderRadius: 10,
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              textAlign: 'right',
            }}
          />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>外观主题</span>
          <div className="segmented">
            <button
              className={`segmented-btn ${draft.theme === 'dark' ? 'active' : ''}`}
              onClick={() => {
                setDraft({ ...draft, theme: 'dark' });
                onThemeChange?.('dark');
              }}
            >
              深色
            </button>
            <button
              className={`segmented-btn ${draft.theme === 'light' ? 'active' : ''}`}
              onClick={() => {
                setDraft({ ...draft, theme: 'light' });
                onThemeChange?.('light');
              }}
            >
              浅色
            </button>
            <button
              className={`segmented-btn ${draft.theme === 'system' ? 'active' : ''}`}
              onClick={() => {
                setDraft({ ...draft, theme: 'system' });
                onThemeChange?.('system');
              }}
            >
              跟随系统
            </button>
          </div>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>关闭窗口最小化到托盘</span>
          <button
            className="toggle-switch"
            data-checked={draft.minimizeToTray}
            onClick={() => setDraft({ ...draft, minimizeToTray: !draft.minimizeToTray })}
          />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>会话收尾记忆提醒</span>
          <button
            className="toggle-switch"
            data-checked={draft.closingReminder}
            onClick={() => setDraft({ ...draft, closingReminder: !draft.closingReminder })}
          />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span>调试模式</span>
          <button
            className="toggle-switch"
            data-checked={draft.debugMode}
            onClick={() => setDraft({ ...draft, debugMode: !draft.debugMode })}
          />
        </div>
      </section>

      {/* Card 2: Dot Email Wake (exclusive wake channel for Dot) */}
      <section
        ref={dotWakeRef}
        className="glass-island enter-pop"
        style={{
          padding: '18px 22px',
          display: 'flex',
          flexDirection: 'column',
          gap: 14,
          animationDelay: '0.03s',
          borderColor: highlightDotWake ? 'var(--accent-blue)' : undefined,
          boxShadow: highlightDotWake ? '0 0 28px color-mix(in srgb, var(--accent-blue) 24%, transparent)' : undefined,
          transition: 'border-color 0.25s ease, box-shadow 0.25s ease',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
            <Mail size={14} strokeWidth={1.8} color="var(--text-secondary)" />
            <span style={{ fontSize: 14, fontWeight: 600 }}>Dot 邮件唤醒</span>
            <span className={`status-dot ${draft.dotWake.enabled ? 'online' : ''}`} />
          </div>
          <button
            className="toggle-switch"
            data-checked={draft.dotWake.enabled}
            onClick={() =>
              setDraft({
                ...draft,
                dotWake: { ...draft.dotWake, enabled: !draft.dotWake.enabled },
              })
            }
          />
        </div>

        <div className="hairline" />

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <span>发件邮箱</span>
          <input
            className="mono"
            value={draft.dotWake.from}
            onChange={(e) => setDraft({ ...draft, dotWake: { ...draft.dotWake, from: e.target.value } })}
            placeholder="sender@gmail.com"
            style={{
              width: 260,
              padding: '6px 11px',
              borderRadius: 10,
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12.5,
              textAlign: 'right',
            }}
          />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <span>收件邮箱</span>
          <input
            className="mono"
            value={draft.dotWake.to}
            onChange={(e) => setDraft({ ...draft, dotWake: { ...draft.dotWake, to: e.target.value } })}
            placeholder="dot-inbox@gmail.com"
            style={{
              width: 260,
              padding: '6px 11px',
              borderRadius: 10,
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12.5,
              textAlign: 'right',
            }}
          />
        </div>

        <button
          onClick={() => setOauthOpen((v) => !v)}
          aria-expanded={oauthOpen}
          style={{
            display: 'inline-flex',
            alignItems: 'center',
            gap: 6,
            alignSelf: 'flex-start',
            fontSize: 12,
            color: 'var(--text-secondary)',
            // 命中区：原来 padding '2px 0' 只有约 21px 高，键盘/指针都太小。
            padding: '8px 4px',
          }}
        >
          <span>OAuth 凭据</span>
          {oauthOpen ? <ChevronUp size={14} strokeWidth={1.8} /> : <ChevronDown size={14} strokeWidth={1.8} />}
        </button>

        {/* 折叠区用现成的 accordion-grid：原来 {oauthOpen && ...} 是硬切，
            换成 data-open 驱动后展开/收起有 0.28s 弹簧过渡。 */}
        <div className="accordion-grid" data-open={oauthOpen}>
          <div className="accordion-inner">
            <div style={{ display: 'flex', flexDirection: 'column', gap: 10, paddingTop: 2 }}>
            {(
              [
                { key: 'clientId', label: 'Client ID', secret: false },
                { key: 'clientSecret', label: 'Client Secret', secret: true },
                { key: 'refreshToken', label: 'Refresh Token', secret: true },
              ] as const
            ).map((f) => (
              <div key={f.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{f.label}</span>
                <input
                  type={f.secret ? 'password' : 'text'}
                  className="mono"
                  value={draft.dotWake[f.key]}
                  onChange={(e) =>
                    setDraft({ ...draft, dotWake: { ...draft.dotWake, [f.key]: e.target.value } })
                  }
                  placeholder={f.secret ? '••••••••' : 'OAuth Client ID'}
                  style={{
                    width: 260,
                    padding: '6px 11px',
                    borderRadius: 10,
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                    fontSize: 12,
                    textAlign: 'right',
                  }}
                />
              </div>
            ))}
            </div>
          </div>
        </div>
      </section>

      {/* Card 3: Service Ports & Paths */}
      <section className="glass-island enter-pop" style={{ padding: '18px 22px', display: 'flex', flexDirection: 'column', gap: 14, animationDelay: '0.06s' }}>
        <div style={{ fontSize: 14, fontWeight: 600 }}>服务端口与路径</div>
        <div className="hairline" />

        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 12 }}>
          {(
            [
              { id: 'control', label: '控制面' },
              { id: 'office', label: '办公室' },
              { id: 'memory', label: '记忆库' },
              { id: 'bili', label: 'B 站' },
              { id: 'douyin', label: '抖音' },
            ] as const
          ).map((item) => (
            <label
              key={item.id}
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                padding: '8px 12px',
                borderRadius: 12,
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
              }}
            >
              <span style={{ color: 'var(--text-secondary)', fontSize: 13 }}>{item.label}</span>
              <input
                type="number"
                className="mono"
                value={draft.ports[item.id]}
                onChange={(e) =>
                  setDraft({
                    ...draft,
                    ports: { ...draft.ports, [item.id]: Number(e.target.value) || 0 },
                  })
                }
                style={{ width: 76, background: 'transparent', border: 'none', textAlign: 'right', fontSize: 13 }}
              />
            </label>
          ))}

          <label
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '8px 12px',
              borderRadius: 12,
              background: 'var(--surface-subtle)',
              border: '1px solid var(--hairline)',
            }}
          >
            <span style={{ color: 'var(--text-secondary)', fontSize: 13 }}>MCP 在线时限</span>
            <span className="mono" style={{ fontSize: 13 }}>
              <input
                type="number"
                value={draft.mcpAliveMin}
                onChange={(e) => setDraft({ ...draft, mcpAliveMin: Number(e.target.value) || 15 })}
                style={{ width: 42, background: 'transparent', border: 'none', textAlign: 'right' }}
              />{' '}
              分钟
            </span>
          </label>
        </div>

        <div className="hairline" />

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <span>数据根目录</span>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <input
              className="mono"
              value={draft.dataRoot}
              onChange={(e) => setDraft({ ...draft, dataRoot: e.target.value })}
              style={{
                width: 220,
                padding: '6px 10px',
                borderRadius: 10,
                background: 'var(--surface-input)',
                border: '1px solid var(--border-glass)',
                fontSize: 12.5,
              }}
            />
            <button className="icon-btn" title="打开目录" onClick={() => openDir('数据根目录', draft.dataRoot)}>
              <FolderOpen size={14} strokeWidth={1.8} />
            </button>
          </div>
        </div>
      </section>

      {/* Card 3: Quick Directories */}
      <section className="glass-island enter-bottom" style={{ padding: '16px 22px', display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12, animationDelay: '0.09s' }}>
        <span style={{ fontSize: 14, fontWeight: 600 }}>快捷目录</span>
        <div style={{ display: 'flex', gap: 8 }}>
          <button className="ghost-btn" onClick={() => openDir('数据目录', resolvedDirs.dataDir)}>
            打开数据目录
          </button>
          <button className="ghost-btn" onClick={() => openDir('模型目录', resolvedDirs.modelsDir)}>
            打开模型目录
          </button>
          <button className="ghost-btn" onClick={() => openDir('日志目录', resolvedDirs.logsDir)}>
            打开日志目录
          </button>
        </div>
      </section>

      {/* Floating Save Bar (appears only when settings are modified) */}
      {dirty && (
        <div
          className="glass-island-strong"
          style={{
            position: 'fixed',
            bottom: 24,
            left: '50%',
            transform: 'translateX(-50%)',
            padding: '8px 12px 8px 18px',
            borderRadius: 999,
            display: 'inline-flex',
            alignItems: 'center',
            gap: 12,
            zIndex: 45,
          }}
        >
          <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>有未保存更改</span>
          <button className="ghost-btn" style={{ borderRadius: 999 }} onClick={() => setDraft(settings)}>
            还原
          </button>
          <button
            className="primary-btn"
            onClick={() => {
              onSaveSettings(draft);
              onNotify('设置已保存');
            }}
          >
            保存设置
          </button>
        </div>
      )}
      </div>
    </div>
  );
}
