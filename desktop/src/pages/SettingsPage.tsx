import { useEffect, useMemo, useRef, useState } from 'react';
import { usePresence } from '../hooks/usePresence';
import { ChevronDown, ChevronUp, Download, Eye, EyeOff, FolderOpen, Mail, Mic, Plus, RefreshCw, ShieldAlert, Trash2 } from 'lucide-react';
import {
  fetchMediaAsrStatus,
  installMediaAsr,
  openExternalPath,
  readDotWakeConfig,
  resolveWorkspacePaths,
  uninstallMediaAsr,
  type MediaAsrStatus,
} from '../api/client';
import { loadAnimationsEnabled, saveAnimationsEnabled } from '../styles/animations';
import {
  loadAudioReactiveConfig,
  saveAudioReactiveConfig,
  type AudioReactiveConfig,
} from '../styles/audioReactive';
import type { AppSettings } from '../api/types';
import { validateDotWakeTargets } from '../api/dotWakeTargets.ts';

const PORT_FIELDS = [
  { id: 'control', label: '控制面' },
  { id: 'office', label: '办公室' },
  { id: 'memory', label: '记忆库' },
  { id: 'media', label: '媒体服务' },
] as const;

type PortId = (typeof PORT_FIELDS)[number]['id'];

// 端口输入框在「空 / 非法输入」时必须保持为空而不是掉成 0，所以界面上显示的是
// 一份独立的文本草稿；draft.ports 始终是数字，dirty 的序列化比较语义不变。
function toPortTexts(ports: AppSettings['ports']): Record<PortId, string> {
  const next = {} as Record<PortId, string>;
  for (const field of PORT_FIELDS) next[field.id] = String(ports[field.id]);
  return next;
}

interface SettingsPageProps {
  navCollapsed: boolean;
  settings: AppSettings;
  liveInstanceId?: string;
  liveDataRoot?: string;
  onSaveSettings: (next: AppSettings) => void | Promise<string[]>;
  onThemeChange?: (nextTheme: AppSettings['theme']) => void;
  animationsEnabled?: boolean;
  onAnimationsChange?: (enabled: boolean) => void;
  audioReactive?: AudioReactiveConfig;
  onAudioReactiveChange?: (next: AudioReactiveConfig) => void;
  onOpenQuickStart?: () => void;
  onNotify: (msg: string) => void;
}

export function SettingsPage({
  navCollapsed,
  settings,
  liveInstanceId,
  liveDataRoot,
  onSaveSettings,
  onThemeChange,
  animationsEnabled: externalAnimations,
  onAnimationsChange,
  audioReactive: externalAudioReactive,
  onAudioReactiveChange,
  onOpenQuickStart,
  onNotify,
}: SettingsPageProps) {
  const [draft, setDraft] = useState<AppSettings>(settings);
  // 端口输入框的显示文本，和 draft.ports（数字）分开存：清空时文本为空，
  // 但 draft 不动，所以既不会显示 0，也不会把 dirty 弄脏。
  const [portTexts, setPortTexts] = useState<Record<PortId, string>>(() => toPortTexts(settings.ports));
  // ⚠️ 2026-12-09：保存中状态（防连点并发保存 + 按钮给反馈）
  const [saving, setSaving] = useState(false);
  // 界面动效开关：软件内部行为，存 localStorage，点了立即生效（不进 draft / 不走保存流程）
  const [localAnimationsOn, setLocalAnimationsOn] = useState(() => loadAnimationsEnabled());
  const animationsOn = externalAnimations !== undefined ? externalAnimations : localAnimationsOn;
  const [localAudioCfg, setLocalAudioCfg] = useState<AudioReactiveConfig>(() => loadAudioReactiveConfig());
  const audioCfg = externalAudioReactive !== undefined ? externalAudioReactive : localAudioCfg;

  const updateAudioCfg = (patch: Partial<AudioReactiveConfig>) => {
    const next: AudioReactiveConfig = { ...audioCfg, ...patch };
    setLocalAudioCfg(next);
    if (onAudioReactiveChange) onAudioReactiveChange(next);
    else saveAudioReactiveConfig(next);
  };
  const [oauthOpen, setOauthOpen] = useState(false);
  const [mcpAliveText, setMcpAliveText] = useState(() => String(settings.mcpAliveMin));
  const [revealedSecrets, setRevealedSecrets] = useState<Record<string, boolean>>({});
  /**
   * ⚠️ 2026-12-09：数据根目录改动要二次确认。
   * 这个值一改，记忆库/办公室/控制面的数据目录整个换掉，端口指向另一套库，
   * 而且保存后界面会整轮重新 hydrate —— 误改一个字符就是「数据不见了」的观感。
   * 只在 dataRoot 真的变了时弹；其他字段照常直接保存。
   */
  const [confirmDataRoot, setConfirmDataRoot] = useState<AppSettings | null>(null);
  const confirmDataRootPresence = usePresence(confirmDataRoot, 170);
  const dataRootCancelRef = useRef<HTMLButtonElement | null>(null);
  const [resolvedDirs, setResolvedDirs] = useState<{ dataDir: string; modelsDir: string; logsDir: string }>({
    dataDir: 'local/data',
    modelsDir: 'local/models',
    logsDir: 'local/data/logs',
  });
  const [asrStatus, setAsrStatus] = useState<MediaAsrStatus | null>(null);
  const [asrBusy, setAsrBusy] = useState(false);
  const [asrConfirmRemove, setAsrConfirmRemove] = useState(false);
  const asrMountedRef = useRef(true);
  const asrPollTimerRef = useRef<number | null>(null);
  useEffect(() => {
    asrMountedRef.current = true;
    return () => {
      asrMountedRef.current = false;
      if (asrPollTimerRef.current !== null) {
        window.clearTimeout(asrPollTimerRef.current);
        asrPollTimerRef.current = null;
      }
    };
  }, []);
  const asrWasRunningRef = useRef(false);

  useEffect(() => {
    resolveWorkspacePaths().then((p) => {
      if (p) setResolvedDirs({ dataDir: p.dataDir, modelsDir: p.modelsDir, logsDir: p.logsDir });
    });
  }, [settings.dataRoot]);

  useEffect(() => {
    let cancelled = false;
    let timer = 0;
    const poll = async (verify = false) => {
      const st = await fetchMediaAsrStatus(verify).catch(() => null);
      if (cancelled) return;
      if (st) {
        const wasRunning = asrWasRunningRef.current;
        asrWasRunningRef.current = !!st.install?.running;
        if (wasRunning && !st.install?.running) {
          if (st.ready) onNotify('本地语音转写已安装就绪，无需重启 UC');
          else if (st.install?.error) onNotify(`语音转写安装失败：${st.install.error}`);
        }
        setAsrStatus(st);
        if (st.install?.running) {
          timer = window.setTimeout(() => void poll(false), 1500);
        }
      }
    };
    void poll(false);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [onNotify]);

  async function handleAsrCheck() {
    if (asrBusy) return;
    setAsrBusy(true);
    try {
      const st = await fetchMediaAsrStatus(true);
      setAsrStatus(st);
      if (!st) onNotify('无法连接媒体服务检测语音转写环境');
      else if (st.ready) onNotify('检测通过：本地语音转写已就绪');
      else onNotify('未检测到可用的本地语音转写组件');
    } finally {
      setAsrBusy(false);
    }
  }

  async function handleAsrInstall() {
    if (asrBusy || asrStatus?.install?.running) return;
    setAsrBusy(true);
    try {
      const res = await installMediaAsr();
      if (!res.ok) {
        onNotify(res.error || '无法启动语音转写安装');
        return;
      }
      onNotify('已开始后台安装本地语音转写组件…');
      asrWasRunningRef.current = true;
      const st = await fetchMediaAsrStatus(false);
      if (st) setAsrStatus(st);
      const tick = async () => {
        if (!asrMountedRef.current) return;
        const cur = await fetchMediaAsrStatus(false);
        if (!asrMountedRef.current) return;
        if (!cur) return;
        setAsrStatus(cur);
        if (cur.install?.running) {
          asrPollTimerRef.current = window.setTimeout(() => void tick(), 1500);
        } else {
          asrWasRunningRef.current = false;
          if (cur.ready) onNotify('本地语音转写已安装就绪，无需重启 UC');
          else if (cur.install?.error) onNotify(`安装失败：${cur.install.error}`);
        }
      };
      asrPollTimerRef.current = window.setTimeout(() => void tick(), 1200);
    } finally {
      setAsrBusy(false);
    }
  }

  async function handleAsrUninstall() {
    if (asrBusy || asrStatus?.install?.running) return;
    setAsrBusy(true);
    setAsrConfirmRemove(false);
    try {
      const res = await uninstallMediaAsr();
      if (!res.ok) {
        onNotify(res.error || '卸载失败');
        return;
      }
      onNotify(res.removed ? '已卸载 UC 托管的本地语音转写组件' : '未安装托管组件');
      const st = await fetchMediaAsrStatus(false);
      setAsrStatus(st);
    } finally {
      setAsrBusy(false);
    }
  }

  // ⚠️ 2026-12-09 修：草稿不能被任意 settings 变化整份冲掉。
  // 原先依赖 [settings]：只要父组件 setSettings 产生新对象就 setDraft(settings)，
  // 而切主题（App.tsx handleThemeChange）恰好会 setSettings ⇒ 用户改了端口/邮箱
  // 还没保存，切一下主题就被静默还原，dirty 也跟着灭掉，数据直接丢了。
  // 现在只在「这些会被本地编辑的字段真的变了」时才同步草稿，主题这类不在草稿里
  // 编辑的字段变化不会影响用户正在输入的内容。
  const editableSig = useMemo(
    () =>
      JSON.stringify({
        ports: settings.ports,
        address: settings.address,
        debugMode: settings.debugMode,
        dataRoot: settings.dataRoot,
        mcpAliveMin: settings.mcpAliveMin,
        dotWake: settings.dotWake,
      }),
    [settings],
  );
  const lastEditableSigRef = useRef(editableSig);
  const dirtyRef = useRef(false);
  dirtyRef.current = JSON.stringify(draft) !== JSON.stringify(settings);
  useEffect(() => {
    if (lastEditableSigRef.current === editableSig) return;
    if (dirtyRef.current) return;
    lastEditableSigRef.current = editableSig;
    setDraft(settings);
    setPortTexts(toPortTexts(settings.ports));
    setMcpAliveText(String(settings.mcpAliveMin));
  }, [editableSig, settings]);

  const dirty = useMemo(() => JSON.stringify(draft) !== JSON.stringify(settings), [draft, settings]);

  // ⚠️ 2026-12-09 修：端口校验从「只认纯数字」升级为范围 + 重复检查。
  // 原先 `/^\d+$/` 过了就算合法：0、99999、两个端口填同一个值都能存进去，
  // 而端口冲突会让服务起不来，用户还以为是别的问题。
  // 现在：非数字 / 越界 / 与其他端口重复 都标红并给就地提示，保存按钮禁用。
  const portErrors = useMemo(() => {
    const errs: Partial<Record<PortId, string>> = {};
    const seen = new Map<number, PortId>();
    for (const f of PORT_FIELDS) {
      const raw = portTexts[f.id];
      if (raw.trim() === '') {
        errs[f.id] = '不能为空';
        continue;
      }
      if (!/^\d+$/.test(raw)) {
        errs[f.id] = '只能填数字';
        continue;
      }
      const n = Number(raw);
      if (n < 1 || n > 65535) {
        errs[f.id] = '需在 1–65535 之间';
        continue;
      }
      const dup = seen.get(n);
      if (dup) {
        errs[f.id] = `与「${PORT_FIELDS.find((x) => x.id === dup)?.label}」重复`;
        continue;
      }
      seen.set(n, f.id);
    }
    return errs;
  }, [portTexts]);
  const hasPortError = Object.keys(portErrors).length > 0;

  // ⚠️ 2026-12-17 L1：远程成员邮件唤醒的 targets 行内校验（纯规则在 api/dotWakeTargets.ts，和保存共用一份）。
  const targetErrors = useMemo(
    () => validateDotWakeTargets(draft.dotWake.targets),
    [draft.dotWake.targets],
  );
  const hasTargetError = Object.keys(targetErrors).length > 0;

  // 只更新显示文本；只有合法数字才写回 draft.ports（保持数字类型），
  // 所以清空输入框不会把 dirty 弄脏，也不会把框里的内容变成 0。
  function handlePortTextChange(id: PortId, raw: string) {
    setPortTexts((prev) => ({ ...prev, [id]: raw }));
    if (!/^\d+$/.test(raw)) return;
    const parsed = Number(raw);
    if (parsed < 1 || parsed > 65535) return;
    setDraft((prev) =>
      prev.ports[id] === parsed ? prev : { ...prev, ports: { ...prev.ports, [id]: parsed } },
    );
  }

  function resetDraft() {
    setDraft(settings);
    setPortTexts(toPortTexts(settings.ports));
    setMcpAliveText(String(settings.mcpAliveMin));
  }

  async function openDir(label: string, path: string) {
    const ok = await openExternalPath(path);
    onNotify(ok ? `已打开${label}` : `预览模式：将打开 ${path}`);
  }

  /**
   * 真正落盘。返回 true = 成功（已提示）；false = 失败（草稿留在界面上）。
   * 抽出来是因为数据根目录变更要先过确认弹窗，两条入口共用这一段。
   */
  async function commitSave(next: AppSettings): Promise<boolean> {
    if (saving) return false;
    setSaving(true);
    try {
      const failed = await onSaveSettings(next);
      // 保存成功的 OAuth 字段回读脱敏值，避免明文留在草稿里；失败的草稿仍保留。
      const didWriteWake = !failed?.some((item) => item.startsWith('实例配置') || item === '远程成员邮件唤醒');
      const dotReadback = didWriteWake ? await readDotWakeConfig() : null;
      if (dotReadback) setDraft((prev) => ({ ...prev, dotWake: dotReadback }));
      if (failed && failed.length > 0) {
        // 失败：草稿原样留在界面上，用户改完能再存
        onNotify(`部分保存失败（其余项可能已写入磁盘）：${failed.join('、')}`);
        return false;
      }
      onNotify('设置已保存');
      return true;
    } finally {
      setSaving(false);
    }
  }

  /** 保存按钮入口：数据根目录变了先确认，其余直接存。 */
  function handleSaveClick() {
    if (saving || hasPortError || hasTargetError) return;
    if (draft.dataRoot.trim() !== settings.dataRoot.trim()) {
      setConfirmDataRoot(draft);
      return;
    }
    void commitSave(draft);
  }

  // 确认弹窗：Esc 取消，打开时焦点落在「取消」上（默认值是危险操作）
  useEffect(() => {
    if (!confirmDataRoot) return;
    dataRootCancelRef.current?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.stopPropagation();
        setConfirmDataRoot(null);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [confirmDataRoot]);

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
        zIndex: 'var(--z-page)',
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
            borderRadius: 'var(--radius-sm)',
            background: 'var(--surface-subtle)',
            border: '1px solid var(--hairline)',
            fontSize: 11,
            color: 'var(--text-secondary)',
          }}
        >
          <span style={{ flexShrink: 0 }}>实例：{liveInstanceId || '未连接'}</span>
          <span style={{ minWidth: 0, flex: 1, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={liveDataRoot || ''}>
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
              borderRadius: 'var(--radius-sm)',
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
          <span id="uc-sw-tray">关闭窗口最小化到托盘</span>
          {/* ⚠️ 2026-12-09 修：补 role=switch + aria-checked + 可访问名称。
              原先只有 data-checked 和 class —— 读屏读不出开关状态和它是干什么的。 */}
          <button
            type="button"
            className="toggle-switch"
            role="switch"
            aria-checked={draft.minimizeToTray}
            aria-labelledby="uc-sw-tray"
            data-checked={draft.minimizeToTray}
            onClick={() => setDraft({ ...draft, minimizeToTray: !draft.minimizeToTray })}
          />
        </div>

        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span id="uc-sw-debug">调试模式</span>
          <button
            type="button"
            className="toggle-switch"
            role="switch"
            aria-checked={draft.debugMode}
            aria-labelledby="uc-sw-debug"
            data-checked={draft.debugMode}
            onClick={() => setDraft({ ...draft, debugMode: !draft.debugMode })}
          />
        </div>

        {/* ⚠️ 2026-12-09 老大要求：动效做成软件内部开关，不读系统偏好/注册表。
            点了立即生效（存 localStorage + 挂 .animations-off 类名），不走下面的保存流程 ——
            这种表现类偏好不该跟端口、邮箱那些需要写后端配置的东西绑在一起。 */}
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <span id="uc-sw-anim">界面动效</span>
          <button
            type="button"
            className="toggle-switch"
            role="switch"
            aria-checked={animationsOn}
            aria-labelledby="uc-sw-anim"
            data-checked={animationsOn}
            onClick={() => {
              const next = !animationsOn;
              setLocalAnimationsOn(next);
              if (onAnimationsChange) {
                onAnimationsChange(next);
              } else {
                saveAnimationsEnabled(next);
                document.documentElement.classList.toggle('animations-off', !next);
              }
              onNotify(next ? '已开启界面动效' : '已关闭界面动效');
            }}
          />
        </div>

        {/* 背景音频响应：总开关 + 两个独立子开关（底部固定频谱 / 鼠标声场随动） */}
        <div style={{ display: 'flex', flexDirection: 'column', gap: 0 }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
            <span
              id="uc-sw-audio"
              title="跟随 Windows 已启用的输出设备驱动点阵背景，不读取麦克风；静音时动效渐隐"
            >
              背景音频响应
            </span>
            <button
              type="button"
              className="toggle-switch"
              role="switch"
              aria-checked={audioCfg.enabled}
              aria-labelledby="uc-sw-audio"
              data-checked={audioCfg.enabled}
              onClick={() => {
                const next = !audioCfg.enabled;
                updateAudioCfg({ enabled: next });
                onNotify(next ? '已开启背景音频响应' : '已关闭背景音频响应');
              }}
            />
          </div>

          <div className="accordion-grid" data-open={audioCfg.enabled}>
            <div className="accordion-inner">
              <div
                style={{
                  marginTop: 10,
                  paddingLeft: 14,
                  marginLeft: 2,
                  borderLeft: '1px solid var(--hairline)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 10,
                  opacity: animationsOn ? 1 : 0.5,
                  transition: 'opacity 0.18s ease',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span
                    id="uc-sw-audio-bottom"
                    style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}
                    title="在背景底部几排点阵呈现柔和微光频谱，不打扰正文阅读"
                  >
                    底部微光频谱
                  </span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={audioCfg.bottomSpectrum}
                    aria-labelledby="uc-sw-audio-bottom"
                    data-checked={audioCfg.bottomSpectrum}
                    onClick={() => updateAudioCfg({ bottomSpectrum: !audioCfg.bottomSpectrum })}
                  />
                </div>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span
                    id="uc-sw-audio-cursor"
                    style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}
                    title="鼠标移到哪，光标周围的 Gemini 光晕就随节拍呼吸与流转"
                  >
                    鼠标声场随动
                  </span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={audioCfg.cursorReactive}
                    aria-labelledby="uc-sw-audio-cursor"
                    data-checked={audioCfg.cursorReactive}
                    onClick={() => updateAudioCfg({ cursorReactive: !audioCfg.cursorReactive })}
                  />
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Card 2: Dot Email Wake (exclusive wake channel for Dot) */}
      <section
        className="glass-island enter-pop"
        style={{
          padding: '18px 22px',
          display: 'flex',
          flexDirection: 'column',
          gap: 14,
          animationDelay: '0.03s',
          transition: 'border-color 0.25s ease, box-shadow 0.25s ease',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
            <Mail size={14} strokeWidth={1.8} color="var(--text-secondary)" />
            <span id="uc-sw-dotwake" style={{ fontSize: 14, fontWeight: 600 }}>远程成员邮件唤醒</span>
            <span className={`status-dot ${draft.dotWake.enabled ? 'online' : ''}`} />
          </div>
          <button
            type="button"
            className="toggle-switch"
            role="switch"
            aria-checked={draft.dotWake.enabled}
            aria-labelledby="uc-sw-dotwake"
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
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-input)',
              border: '1px solid var(--border-glass)',
              fontSize: 12.5,
              textAlign: 'right',
            }}
          />
        </div>

        <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
            <span style={{ fontSize: 13, fontWeight: 500 }}>唤醒目标（targets）</span>
            <button
              type="button"
              onClick={() =>
                setDraft({
                  ...draft,
                  dotWake: {
                    ...draft.dotWake,
                    targets: [
                      ...(draft.dotWake.targets ?? []),
                      { id: '', to: '', subjectPrefix: '' },
                    ],
                  },
                })
              }
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                padding: '4px 10px',
                borderRadius: 'var(--radius-pill)',
                fontSize: 12,
                background: 'var(--surface-subtle)',
                border: '1px solid var(--border-glass)',
                color: 'var(--text-primary)',
              }}
            >
              <Plus size={12} strokeWidth={2} />
              <span>添加成员</span>
            </button>
          </div>

          {(draft.dotWake.targets ?? []).length === 0 ? (
            <div
              style={{
                padding: '10px 12px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-subtle)',
                border: '1px dashed var(--hairline)',
                fontSize: 12,
                color: 'var(--text-muted)',
              }}
            >
              尚未添加唤醒目标，点击右上角「添加成员」配置远程成员（如 dot、gemini）。
            </div>
          ) : (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
              {(draft.dotWake.targets ?? []).map((target, idx) => {
                const updateTarget = (patch: Partial<typeof target>) => {
                  const nextTargets = [...(draft.dotWake.targets ?? [])];
                  nextTargets[idx] = { ...target, ...patch };
                  setDraft({ ...draft, dotWake: { ...draft.dotWake, targets: nextTargets } });
                };
                const removeTarget = () => {
                  const nextTargets = (draft.dotWake.targets ?? []).filter((_, i) => i !== idx);
                  setDraft({ ...draft, dotWake: { ...draft.dotWake, targets: nextTargets } });
                };
                const rowError = targetErrors[idx];
                return (
                  <div key={idx} style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                  <div
                    style={{
                      display: 'grid',
                      gridTemplateColumns: 'minmax(88px, 110px) minmax(0, 1fr) minmax(110px, 180px) 28px',
                      gap: 8,
                      alignItems: 'center',
                    }}
                  >
                    <input
                      className="mono"
                      value={target.id}
                      onChange={(e) => updateTarget({ id: e.target.value })}
                      placeholder="成员 id (如 gemini)"
                      aria-label={`目标 ${idx + 1} 成员 ID`}
                      aria-invalid={rowError ? true : undefined}
                      style={{
                        padding: '6px 9px',
                        borderRadius: 'var(--radius-sm)',
                        background: 'var(--surface-input)',
                        border: `1px solid ${rowError ? 'var(--accent-red, #e5484d)' : 'var(--border-glass)'}`,
                        fontSize: 12,
                      }}
                    />
                    <input
                      className="mono"
                      value={target.to}
                      onChange={(e) => updateTarget({ to: e.target.value })}
                      placeholder="收件邮箱 (inbox@gmail.com)"
                      aria-label={`目标 ${idx + 1} 收件邮箱`}
                      aria-invalid={rowError ? true : undefined}
                      style={{
                        padding: '6px 9px',
                        borderRadius: 'var(--radius-sm)',
                        background: 'var(--surface-input)',
                        border: `1px solid ${rowError ? 'var(--accent-red, #e5484d)' : 'var(--border-glass)'}`,
                        fontSize: 12,
                      }}
                    />
                    <input
                      className="mono"
                      value={target.subjectPrefix ?? ''}
                      onChange={(e) => updateTarget({ subjectPrefix: e.target.value })}
                      placeholder="主题前缀 (可选)"
                      aria-label={`目标 ${idx + 1} 主题前缀`}
                      style={{
                        padding: '6px 9px',
                        borderRadius: 'var(--radius-sm)',
                        background: 'var(--surface-input)',
                        border: '1px solid var(--border-glass)',
                        fontSize: 12,
                      }}
                    />
                    <button
                      type="button"
                      className="icon-btn"
                      aria-label={`删除目标 ${target.id || idx + 1}`}
                      title="删除目标"
                      onClick={removeTarget}
                      style={{ width: 28, height: 28, color: 'var(--text-muted)' }}
                    >
                      <Trash2 size={13} strokeWidth={1.8} />
                    </button>
                  </div>
                  {rowError && (
                    <div
                      role="alert"
                      style={{ fontSize: 11.5, color: 'var(--accent-red, #e5484d)', paddingLeft: 2 }}
                    >
                      {rowError}
                    </div>
                  )}
                  </div>
                );
              })}
            </div>
          )}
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
                { key: 'clientId', label: 'Client ID', secret: false, placeholder: 'OAuth Client ID' },
                { key: 'clientSecret', label: 'Client Secret', secret: true, placeholder: '••••••••' },
                { key: 'refreshToken', label: 'Refresh Token', secret: true, placeholder: '••••••••' },
                { key: 'proxy', label: 'Proxy（可选）', secret: false, placeholder: 'http://127.0.0.1:7890' },
              ] as const
            ).map((f) => {
              const revealed = Boolean(revealedSecrets[f.key]);
              return (
                <div key={f.key} style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                  <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{f.label}</span>
                  <div style={{ position: 'relative', width: 260, display: 'flex', alignItems: 'center' }}>
                    <input
                      type={f.secret && !revealed ? 'password' : 'text'}
                      className="mono"
                      value={draft.dotWake[f.key] ?? ''}
                      onChange={(e) =>
                        setDraft({ ...draft, dotWake: { ...draft.dotWake, [f.key]: e.target.value } })
                      }
                      placeholder={
                        f.key === 'clientSecret' && draft.dotWake.clientSecretConfigured
                          ? '已配置（留空保持不变）'
                          : f.key === 'refreshToken' && draft.dotWake.refreshTokenConfigured
                            ? '已配置（留空保持不变）'
                            : f.placeholder
                      }
                      style={{
                        width: '100%',
                        padding: f.secret ? '6px 32px 6px 11px' : '6px 11px',
                        borderRadius: 'var(--radius-sm)',
                        background: 'var(--surface-subtle)',
                        border: '1px solid var(--hairline)',
                        fontSize: 12,
                        textAlign: 'right',
                      }}
                    />
                    {f.secret && (
                      <button
                        type="button"
                        className="icon-btn"
                        aria-label={revealed ? `隐藏 ${f.label}` : `显示 ${f.label}`}
                        title={revealed ? `隐藏 ${f.label}` : `显示 ${f.label}`}
                        onClick={() =>
                          setRevealedSecrets((prev) => ({ ...prev, [f.key]: !prev[f.key] }))
                        }
                        style={{
                          position: 'absolute',
                          right: 3,
                          width: 24,
                          height: 24,
                          padding: 0,
                          color: 'var(--text-muted)',
                        }}
                      >
                        {revealed ? <EyeOff size={13} strokeWidth={1.8} /> : <Eye size={13} strokeWidth={1.8} />}
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
            </div>
          </div>
        </div>
      </section>

      {/* Card 3: Service Ports & Paths */}
      <section className="glass-island enter-pop" style={{ padding: '18px 22px', display: 'flex', flexDirection: 'column', gap: 14, animationDelay: '0.06s' }}>
        <div style={{ fontSize: 14, fontWeight: 600 }}>服务端口与路径</div>
        <div className="hairline" />

        <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 12 }}>
          {PORT_FIELDS.map((item) => {
            const err = portErrors[item.id];
            return (
              <label
                key={item.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  padding: '8px 12px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-subtle)',
                  // ⚠️ 2026-12-09：有错就标红边框，并给就地提示
                  border: `1px solid ${err ? 'var(--accent-red)' : 'var(--hairline)'}`,
                }}
              >
                <span style={{ color: 'var(--text-secondary)', fontSize: 13 }}>
                  {item.label}
                  {err && (
                    <span style={{ marginLeft: 6, fontSize: 11, color: 'var(--accent-red)' }}>
                      {err}
                    </span>
                  )}
                </span>
                <input
                  type="text"
                  inputMode="numeric"
                  className="mono"
                  value={portTexts[item.id]}
                  aria-label={`${item.label}端口`}
                  aria-invalid={Boolean(err)}
                  aria-describedby={err ? `uc-port-err-${item.id}` : undefined}
                  onChange={(e) => handlePortTextChange(item.id, e.target.value)}
                  style={{ width: 76, background: 'transparent', border: 'none', textAlign: 'right', fontSize: 13 }}
                />
                {err && <span id={`uc-port-err-${item.id}`} style={{ display: 'none' }}>{err}</span>}
              </label>
            );
          })}

          <label
            style={{
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              padding: '8px 12px',
              borderRadius: 'var(--radius-control)',
              background: 'var(--surface-subtle)',
              border: '1px solid var(--hairline)',
            }}
          >
            <span style={{ color: 'var(--text-secondary)', fontSize: 13 }}>MCP 在线时限</span>
            <span className="mono" style={{ fontSize: 13 }}>
              <input
                type="text"
                inputMode="numeric"
                value={mcpAliveText}
                onChange={(e) => {
                  const raw = e.target.value;
                  setMcpAliveText(raw);
                  const n = Number(raw.trim());
                  if (raw.trim() !== '' && Number.isFinite(n) && n >= 1) {
                    setDraft({ ...draft, mcpAliveMin: Math.round(n) });
                  }
                }}
                onBlur={() => {
                  const n = Number(mcpAliveText.trim());
                  const valid = mcpAliveText.trim() !== '' && Number.isFinite(n) && n >= 1 ? Math.round(n) : 15;
                  setMcpAliveText(String(valid));
                  if (valid !== draft.mcpAliveMin) {
                    setDraft({ ...draft, mcpAliveMin: valid });
                  }
                }}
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
                borderRadius: 'var(--radius-sm)',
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

      {/* Card 4: Optional Component - Local Speech Recognition (SenseVoice) */}
      <section className="glass-island enter-bottom" style={{ padding: '18px 22px', display: 'flex', flexDirection: 'column', gap: 12, animationDelay: '0.11s' }}>
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <Mic size={15} strokeWidth={1.8} />
            <span style={{ fontSize: 14, fontWeight: 600 }}>可选组件 · 本地语音转写</span>
            <span
              style={{
                fontSize: 11.5,
                padding: '2px 8px',
                borderRadius: 'var(--radius-pill)',
                background: asrStatus?.install?.running
                  ? 'rgba(245, 158, 11, 0.16)'
                  : asrStatus?.ready
                    ? 'rgba(34, 197, 94, 0.16)'
                    : 'var(--surface-subtle)',
                color: asrStatus?.install?.running
                  ? 'var(--accent-amber)'
                  : asrStatus?.ready
                    ? 'var(--accent-green)'
                    : 'var(--text-secondary)',
                border: '1px solid var(--hairline)',
              }}
            >
              {asrStatus?.install?.running
                ? '安装中'
                : asrStatus?.ready
                  ? asrStatus.source === 'env'
                    ? '已就绪（环境变量）'
                    : '已就绪（独立组件）'
                  : asrStatus
                    ? '未安装'
                    : '检测中'}
            </span>
          </div>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <button
              type="button"
              className="ghost-btn"
              disabled={asrBusy || !!asrStatus?.install?.running}
              onClick={() => void handleAsrCheck()}
              style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}
            >
              <RefreshCw size={13} strokeWidth={1.8} />
              检测环境
            </button>
            {(!asrStatus?.ready || asrStatus.source === 'none') && (
              <button
                type="button"
                className="primary-btn"
                disabled={asrBusy || !!asrStatus?.install?.running || !asrStatus}
                onClick={() => void handleAsrInstall()}
                style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}
              >
                <Download size={13} strokeWidth={1.8} />
                {asrStatus?.install?.running ? '安装中…' : '一键安装'}
              </button>
            )}
            {asrStatus?.managedInstalled && !asrStatus.install?.running && (
              asrConfirmRemove ? (
                <>
                  <button type="button" className="ghost-btn" disabled={asrBusy} onClick={() => setAsrConfirmRemove(false)}>
                    取消
                  </button>
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={asrBusy}
                    onClick={() => void handleAsrUninstall()}
                    style={{ color: 'var(--accent-red)', borderColor: 'var(--accent-red)' }}
                  >
                    确认卸载
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={asrBusy}
                  onClick={() => setAsrConfirmRemove(true)}
                  style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}
                >
                  <Trash2 size={13} strokeWidth={1.8} />
                  卸载
                </button>
              )
            )}
          </div>
        </div>
        <div style={{ fontSize: 12.5, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
          用于视频理解与分段观看时在本地转写视频人声（SenseVoice Small INT8 + sherpa-onnx，约 160 MB 模型 + 独立 Python 环境），不访问麦克风、不上传云端。不需要可不装。
        </div>
        {asrStatus && (
          <div
            className="mono"
            style={{
              display: 'flex',
              flexWrap: 'wrap',
              gap: '6px 16px',
              padding: '8px 12px',
              borderRadius: 'var(--radius-sm)',
              background: 'var(--surface-subtle)',
              border: '1px solid var(--hairline)',
              fontSize: 11.5,
              color: 'var(--text-secondary)',
            }}
          >
            <span>推理环境：{asrStatus.hasPython ? '已就绪' : asrStatus.hostTools.uv ? '待创建（检测到 uv）' : asrStatus.hostTools.python ? '待创建（检测到 Python）' : '缺少 Python / uv'}</span>
            <span>模型文件：{asrStatus.hasModel ? '已就绪' : '未下载'}</span>
            {asrStatus.diskBytes > 0 && (
              <span>已占空间：{(asrStatus.diskBytes / (1024 * 1024)).toFixed(1)} MB</span>
            )}
          </div>
        )}
        {(asrStatus?.install?.running || asrStatus?.install?.error || asrStatus?.install?.message) && (
          <div
            style={{
              fontSize: 12,
              color: asrStatus.install.error ? 'var(--accent-red)' : 'var(--text-secondary)',
            }}
          >
            {asrStatus.install.message}
          </div>
        )}
      </section>

      {/* Floating Save Bar (appears only when settings are modified) */}
      {dirty && (
        <div
          className="glass-island-strong enter-bottom-center"
          style={{
            position: 'fixed',
            bottom: 24,
            left: '50%',
            transform: 'translateX(-50%)',
            padding: '8px 12px 8px 18px',
            borderRadius: 'var(--radius-pill)',
            display: 'inline-flex',
            alignItems: 'center',
            gap: 12,
            zIndex: 'var(--z-panel)',
          }}
        >
          <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>有未保存更改</span>
          <button
            type="button"
            className="ghost-btn"
            style={{ borderRadius: 'var(--radius-pill)' }}
            disabled={saving}
            onClick={resetDraft}
          >
            还原
          </button>
          {/* ⚠️ 2026-12-09 修：按真实结果提示 + 保存中禁用。
              原先 `onSaveSettings(draft); onNotify('设置已保存')` —— 不等结果、
              写盘失败也提示「已保存」，而且没 pending 态、连点会并发多次保存。 */}
          <button
            type="button"
            className="primary-btn"
            // ⚠️ 2026-12-09：端口有错时禁用保存，否则校验形同虚设
            disabled={saving || hasPortError || hasTargetError}
            aria-busy={saving}
            onClick={handleSaveClick}
          >
            {saving ? '保存中…' : '保存设置'}
          </button>
        </div>
      )}

      {/* ⚠️ 2026-12-09：数据根目录变更确认（范式照 MediaPage 的高危开关确认框） */}
      {confirmDataRootPresence.present && confirmDataRootPresence.value && (
        <div
          className="backdrop-in"
          data-closing={confirmDataRootPresence.closing || undefined}
          onClick={() => setConfirmDataRoot(null)}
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
            aria-label="确认更改数据根目录"
            onClick={(e) => e.stopPropagation()}
            style={{ width: 380, padding: 20, display: 'flex', flexDirection: 'column', gap: 14 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, color: 'var(--accent-amber)', fontWeight: 600 }}>
              <ShieldAlert size={14} strokeWidth={1.8} />
              <span>确认更改数据根目录</span>
            </div>
            <div style={{ fontSize: 13, color: 'var(--text-secondary)', lineHeight: 1.6 }}>
              保存后记忆库、办公室和控制面的数据目录会整个切到新位置，界面会重新加载全部数据。
              原目录里的数据不会被删除，但当前界面看到的内容会换成新目录的。
            </div>
            <div
              className="mono"
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 4,
                padding: '8px 10px',
                borderRadius: 'var(--radius-sm)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                fontSize: 11.5,
                color: 'var(--text-secondary)',
                wordBreak: 'break-all',
              }}
            >
              <span>原：{settings.dataRoot || '（空）'}</span>
              <span style={{ color: 'var(--text-primary)' }}>新：{confirmDataRootPresence.value.dataRoot || '（空）'}</span>
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
              <button ref={dataRootCancelRef} className="ghost-btn" onClick={() => setConfirmDataRoot(null)}>
                取消
              </button>
              <button
                className="primary-btn"
                disabled={saving}
                aria-busy={saving}
                onClick={async () => {
                  const next = confirmDataRootPresence.value!;
                  setConfirmDataRoot(null);
                  await commitSave(next);
                }}
              >
                {saving ? '保存中…' : '确认更改'}
              </button>
            </div>
          </div>
        </div>
      )}
      </div>
    </div>
  );
}
