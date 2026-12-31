import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ackOfficeAlert,
  clearMemberAvatar,
  clearOfficeBinding,
  closeOfficeTask,
  ensureAllServices,
  ensureDesktopServices,
  fetchControlLogs,
  fetchGitHubStatus,
  fetchMemoryGraph,
  fetchMemoryRuntimeMetrics,
  fetchOfficeAddress,
  fetchOfficeAlerts,
  fetchOfficeMembers,
  fetchOfficeMessages,
  fetchOfficeTasks,
  fetchPermanentMemos,
  getInstanceConfig,
  INITIAL_LOGS,
  INITIAL_SETTINGS,
  kickOfficeMember,
  logoutGitHub,
  probeBackendServices,
  readDotWakeConfig,
  readMemberProfiles,
  readWindowPrefs,
  reassignOfficeTask,
  requestBackend,
  restartService,
  saveMemberAvatar,
  saveOfficeAddress,
  sendOfficeMessage,
  setAudioReactive,
  setInstanceConfig,
  setOfficeBinding,
  setOfficeDebug,
  stopAllServices,
  stopService,
  updateAgentNick,
  wakeOfficeMember,
  writeDotWakeConfig,
  writeMemberProfiles,
  fetchMediaAudit, fetchP2Tasks, getTauriInvoke,
  writeWindowPrefs,
} from './api/client';
import { controlGardenExtension } from './api/garden';
import { probeTunnelServiceStatus, setTunnelEnabled } from './api/tunnel';
import type {
  AppSettings,
  ExtensionSummary,
  GitHubStatus,
  GraphMemoryEdge,
  GraphMemoryNode,
  LogEntry,
  MemberProfileMap,
  MemoryRuntimeMetrics,
  NavPage,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  PermanentMemo,
  ServiceId,
  ServiceStatusItem,
} from './api/types';
import { CustomContextMenu } from './components/ContextMenu';
import { GitHubLoginModal } from './components/GitHubLoginModal';
import { LeftNavIsland } from './components/LeftNavIsland';
import { QuickStartModal } from './components/QuickStartModal';
import { UpdateModal } from './components/UpdateModal';
import { UcSplashAndDots } from './components/UcSplashAndDots';
import { WindowTitlebar } from './components/WindowTitlebar';
import { LogsPage } from './pages/LogsPage';
import { BrowserPage } from './pages/BrowserPage';
import { GitPage } from './pages/GitPage';
import { PageErrorBoundary } from './components/PageErrorBoundary';
import { MediaPage } from './pages/MediaPage';
import { MemoryPage } from './pages/MemoryPage';
import { OfficePage, type TaskAssignPayload } from './pages/OfficePage';
import { SettingsPage } from './pages/SettingsPage';
import { TunnelPage } from './pages/TunnelPage';
import { UsagePage } from './pages/UsagePage';
import type { ContextRingSample } from './components/contextRingState';
import type { AgentUsageSummary } from './pages/usageHeatmap';
import { VrGardenPage } from './pages/VrGardenPage';
import { buildMemberEvidenceMap } from './utils/memberClassification';
import { applyThemeToDom, loadSavedTheme, saveAndApplyTheme, type ThemePreference } from './styles/theme';
import { loadAnimationsEnabled, saveAnimationsEnabled } from './styles/animations';
import {
  checkAppUpdate,
  getIgnoredUpdateVersion,
  setIgnoredUpdateVersion,
  type AppUpdateInfo,
} from './utils/updater';
import {
  loadAudioReactiveConfig,
  saveAudioReactiveConfig,
  shouldCaptureAudio,
  type AudioReactiveConfig,
} from './styles/audioReactive';

export function App() {
  const [activePage, setActivePage] = useState<NavPage>('office');
  const [browserMounted, setBrowserMounted] = useState(false);

  useEffect(() => {
    if (activePage === 'browser' && !browserMounted) {
      setBrowserMounted(true);
    }
  }, [activePage, browserMounted]);
  const [navCollapsed, setNavCollapsed] = useState(false);
  const [navOverlayOpen, setNavOverlayOpen] = useState(false);
  const [ctxMenuOpen, setCtxMenuOpen] = useState(false);

  // Splash & Boot Progress State (dual white beams act as real backend + first-screen progress)
  const [bootProgress, setBootProgress] = useState(0);
  const [bootFailed, setBootFailed] = useState(false);
  const [replayKey, setReplayKey] = useState(0);
  const [bootHydrateEpoch, setBootHydrateEpoch] = useState(0);
  const bootHydrateEpochRef = useRef(0);
  const officeReadyResolverRef = useRef<{ epoch: number; resolve: () => void } | null>(null);
  const officeReadyDoneEpochRef = useRef(0);
  const activePageRef = useRef(activePage);
  activePageRef.current = activePage;
  const [workspaceEntered, setWorkspaceEntered] = useState(false);
  const [logoLanded, setLogoLanded] = useState(false);
  const [quickStartOpen, setQuickStartOpen] = useState(false);
  const [onboardingMode, setOnboardingMode] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem('uc.quickstart.seen.v8') !== '1';
    } catch {
      return false;
    }
  });
  const [wizardFromSplash, setWizardFromSplash] = useState(false);
  const wizardRevealRef = useRef<HTMLDivElement | null>(null);

  // App Domain State
  const [services, setServices] = useState<ServiceStatusItem[]>([
    { id: 'control', label: '控制面', phase: 'starting', port: 19395 },
    { id: 'office', label: '办公室', phase: 'starting', port: 8787 },
    { id: 'memory', label: '记忆库', phase: 'starting', port: 19391 },
    { id: 'media', label: '媒体账号', phase: 'stopped', port: 19394 },
    { id: 'git', label: 'Git', phase: 'starting', port: 19398 },
  ]);
  // 独立 Go 辅助进程 uc-tsnet 状态（纯只读 tunnel_status，默认关闭、绝不随「全部拉起」自动开放公网）
  const [tunnelService, setTunnelService] = useState<ServiceStatusItem>({
    id: 'tunnel',
    label: '公网隧道',
    phase: 'stopped',
    port: 443,
    portText: 'tsnet',
    statusLabel: '已停止',
    isExtension: true,
  });
  const [tunnelSyncSeq, setTunnelSyncSeq] = useState(0);
  const [extensions, setExtensions] = useState<ExtensionSummary[]>([]);
  const [backendLive, setBackendLive] = useState(false);
  const [liveInstanceInfo, setLiveInstanceInfo] = useState<{ instanceId?: string; dataRoot?: string }>({});
  // ⚠️ 2026-12-09：Git 端口不进设置页（Git 板块默认启、端口由环境变量定），
  // 但保存设置时必须原样带回 setInstanceConfig，否则写回去的 config 缺字段、
  // 后端 resolve_service_port("git") 拿不到端口，Git 页就空了。
  const [liveGitPort, setLiveGitPort] = useState<number | null>(null);
  const [memberProfiles, setMemberProfiles] = useState<MemberProfileMap>({});
  const [members, setMembers] = useState<OfficeMember[]>([]);
  // 成员唤醒方式证据（2026-12-16）：控制面 agents 的 hosts/sessions/officeBinding + office 在线 id。
  // 花园成员卡据此按「本机直连 / 邮件远程唤醒」分组，零硬编码成员名。
  const [memberWakeEvidence, setMemberWakeEvidence] = useState<{
    agents: Array<{
      id: string;
      hosts?: unknown;
      sessions?: number;
      officeBinding?: { sessionId?: string | null; purpose?: string } | null;
    }>;
    officeOnlineIds: string[];
  }>({ agents: [], officeOnlineIds: [] });
  const [contextSnapshots, setContextSnapshots] = useState<Record<string, ContextRingSample>>(() => {
    try {
      const raw = window.localStorage.getItem('uc.contextSnapshots.cache.v1');
      if (!raw) return {};
      const parsed = JSON.parse(raw);
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
        ? (parsed as Record<string, ContextRingSample>)
        : {};
    } catch {
      return {};
    }
  });
  const [contextReadFailed, setContextReadFailed] = useState(false);
  const [messages, setMessages] = useState<OfficeMessage[]>([]);
  const [hasMoreMessages, setHasMoreMessages] = useState(false);
  const [tasks, setTasks] = useState<OfficeTask[]>([]);
  const [alerts, setAlerts] = useState<OfficeAlert[]>([]);
  const [permanentMemos, setPermanentMemos] = useState<PermanentMemo[]>([]);
  const [graphNodes, setGraphNodes] = useState<GraphMemoryNode[]>([]);
  const [graphEdges, setGraphEdges] = useState<GraphMemoryEdge[]>([]);
  const [memoryMetrics, setMemoryMetrics] = useState<MemoryRuntimeMetrics>({
    totalHours: 0,
    sessionMs: 0,
    effectiveHours: 0,
    bufferTotal: 0,
    sinkPct: 30,
    refineNoteCount: 100,
  });
  const [logs, setLogs] = useState<LogEntry[]>(INITIAL_LOGS);
  const [settings, setSettings] = useState<AppSettings>(() => ({
    ...INITIAL_SETTINGS,
    theme: loadSavedTheme(),
  }));
  const [resolvedTheme, setResolvedTheme] = useState<'dark' | 'light'>(() =>
    applyThemeToDom(loadSavedTheme()),
  );
  const [animationsEnabled, setAnimationsEnabled] = useState<boolean>(() => loadAnimationsEnabled());
  const [audioReactive, setAudioReactiveState] = useState<AudioReactiveConfig>(() => loadAudioReactiveConfig());
  const [windowVisible, setWindowVisible] = useState<boolean>(() =>
    typeof document === 'undefined' ? true : !document.hidden,
  );
  const [memoryJumpMember, setMemoryJumpMember] = useState<OfficeMember['id'] | null>(null);
  const [usageByAgent, setUsageByAgent] = useState<AgentUsageSummary[]>([]);
  const [toast, setToast] = useState<{ id: number; text: string; tone: 'info' | 'ok' | 'warn' | 'err' } | null>(null);
  const toastSeqRef = useRef(0);

  const lastLogSeqRef = useRef(0);
  // ⚠️ 2026-12-09 修：本地追加日志的 seq 改用独立单调计数器。
  // 原先是 `(prev[prev.length-1]?.seq ?? 100) + 1` —— 清屏后 prev 为空就从 101 重新起算，
  // 而后端日志的 seq 也可能落在 101 附近 ⇒ React key 重复、行展开/去重错乱。
  // 计数器只在整轮 hydrate 重置一次（见 handleSaveSettings），清屏不影响它继续涨。
  const localLogSeqRef = useRef(1_000_000);
  const profilesRef = useRef<MemberProfileMap>({});
  const [ghStatus, setGhStatus] = useState<GitHubStatus | null>(null);
  const [ghLoginOpen, setGhLoginOpen] = useState(false);
  const [updateInfo, setUpdateInfo] = useState<AppUpdateInfo | null>(null);
  const [updateModalOpen, setUpdateModalOpen] = useState(false);
  const [updateChecking, setUpdateChecking] = useState(false);
  const [ignoredUpdateVersion, setIgnoredUpdateVersionState] = useState<string>(() => getIgnoredUpdateVersion());

  const runUpdateCheck = useCallback(async (force = false) => {
    setUpdateChecking(true);
    try {
      const info = await checkAppUpdate(force);
      if (info) setUpdateInfo(info);
    } catch {
      // 网络受限或 GitHub 限流时静默忽略，不打扰主流程
    } finally {
      setUpdateChecking(false);
    }
  }, []);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      void runUpdateCheck(false);
    }, 3500);
    return () => window.clearTimeout(timer);
  }, [runUpdateCheck]);

  const updateAvailable = Boolean(
    updateInfo?.hasUpdate && updateInfo.latestVersion && updateInfo.latestVersion !== ignoredUpdateVersion,
  );
  const ghSeqRef = useRef(0);
  const hydrateGenRef = useRef(0);

  useEffect(() => {
    profilesRef.current = memberProfiles;
  }, [memberProfiles]);

  const applyProfilesToMembers = useCallback((list: OfficeMember[], profs: MemberProfileMap): OfficeMember[] => {
    return list.map((m) => {
      const p = profs[m.id];
      const nextName = p?.nick?.trim() || m.name;
      return {
        ...m,
        name: nextName,
        short: nextName.slice(0, 1) || m.short,
        avatarUrl: p?.avatarDataUrl || m.avatarUrl,
      };
    });
  }, []);

  const notify = useCallback((msg: string) => {
    const tone: 'info' | 'ok' | 'warn' | 'err' =
      /失败|错误|不可用|无效|异常|无法/.test(msg)
        ? 'err'
        : /离线|取消|未落盘|受限|较长|警告|冲突|合并中/.test(msg)
          ? 'warn'
          : /已保存|已复制|已剪切|已重启|已拉起|已停止|已派发|已开启|已关闭|已更新|已确认|已恢复|已刷新|已 Star|已 Fork|已解除|已将|已为|已加载|已收口|已登录|已退出/.test(msg)
            ? 'ok'
            : 'info';
    setToast({ id: ++toastSeqRef.current, text: msg, tone });
  }, []);

  // ⚠️ 2026-12-09：动效开关是软件内部行为（不读系统偏好/注册表）。
  // 关闭时给 <html> 加 .animations-off，global.css 按类名关过渡与主题渐变。
  useEffect(() => {
    document.documentElement.classList.toggle('animations-off', !animationsEnabled);
  }, [animationsEnabled]);

  const handleAnimationsChange = useCallback((next: boolean) => {
    setAnimationsEnabled(next);
    saveAnimationsEnabled(next);
    document.documentElement.classList.toggle('animations-off', !next);
  }, []);

  const handleAudioReactiveChange = useCallback((next: AudioReactiveConfig) => {
    setAudioReactiveState(next);
    saveAudioReactiveConfig(next);
  }, []);

  useEffect(() => {
    const onContextMenu = (e: MouseEvent) => {
      const target = e.target as HTMLElement | null;
      const isEditable = Boolean(target && (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA'));
      const hasSelection = Boolean(window.getSelection()?.toString().trim());
      setCtxMenuOpen(isEditable || hasSelection);
    };
    const closeCtx = () => setCtxMenuOpen(false);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setCtxMenuOpen(false);
    };
    window.addEventListener('contextmenu', onContextMenu);
    window.addEventListener('pointerdown', closeCtx);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('contextmenu', onContextMenu);
      window.removeEventListener('pointerdown', closeCtx);
      window.removeEventListener('keydown', onKey);
    };
  }, []);

  useEffect(() => {
    const onVis = () => setWindowVisible(!document.hidden);
    document.addEventListener('visibilitychange', onVis);
    return () => document.removeEventListener('visibilitychange', onVis);
  }, []);

  // 背景音频响应：仅在「窗口可见 + 动效开 + 总开关开 + 至少一个子开关开」时启动后端 WASAPI Loopback
  const audioCaptureActive = windowVisible && shouldCaptureAudio(audioReactive, animationsEnabled);
  useEffect(() => {
    let cancelled = false;
    let retry: number | undefined;
    const apply = async (attempt = 0) => {
      const started = await setAudioReactive(audioCaptureActive);
      if (cancelled || !audioCaptureActive || started) return;
      if (attempt < 2) {
        retry = window.setTimeout(() => void apply(attempt + 1), 300 * (attempt + 1));
      } else {
        notify('背景音频响应没启动，请关掉再打开试一次');
      }
    };
    void apply();
    return () => {
      cancelled = true;
      if (retry !== undefined) window.clearTimeout(retry);
    };
  }, [audioCaptureActive, notify]);

  useEffect(() => {
    setResolvedTheme(saveAndApplyTheme(settings.theme));
    if (settings.theme !== 'system') return;
    const mq = window.matchMedia?.('(prefers-color-scheme: light)');
    if (!mq) return;
    const onChange = () => setResolvedTheme(applyThemeToDom('system'));
    mq.addEventListener?.('change', onChange);
    return () => mq.removeEventListener?.('change', onChange);
  }, [settings.theme]);

  const handleThemeChange = useCallback((nextTheme: ThemePreference) => {
    setSettings((prev) => ({ ...prev, theme: nextTheme }));
    // ⚠️ 2026-12-09：animate=true —— 用户主动点才播过渡。
    // 上面那个 [settings.theme] effect 也会跑一次 saveAndApplyTheme(不带 animate)，
    // 但 applyThemeToDom 里有「主题真的变了才播」的保护，所以第二次不会重复闪。
    setResolvedTheme(saveAndApplyTheme(nextTheme, true));
  }, []);

  const refreshTunnelServiceStatus = useCallback(async () => {
    const next = await probeTunnelServiceStatus();
    setTunnelService(next);
  }, []);

  const toastId = toast?.id;
  useEffect(() => {
    if (toastId === undefined) return;
    const t = window.setTimeout(() => setToast(null), 2800);
    return () => window.clearTimeout(t);
  }, [toastId]);

  const refreshGitHubStatus = useCallback(async () => {
    const seq = ++ghSeqRef.current;
    const r = await fetchGitHubStatus();
    if (seq !== ghSeqRef.current) return;
    setGhStatus(r.ok && r.status ? r.status : null);
  }, []);

  const mediaReady = services.some((s) => s.id === 'media' && s.phase === 'ready');
  const mediaNoticeTimes = useRef(new Map<string, number>());
  useEffect(() => {
    if (!mediaReady) return;
    let stopped = false;
    let timer = 0;
    const poll = async () => {
      try {
        const os = localStorage.getItem('uc.media.windows-notice') === '1';
        const [rows, inbox] = await Promise.all([fetchMediaAudit(100), os ? fetchP2Tasks({limit:100}) : null]);
        if (stopped) return;
        const now = Date.now();
        const seen = mediaNoticeTimes.current;
        for (const [key, time] of seen) if (now - time >= 60000) seen.delete(key);
        const alerts: string[] = [];
        for (const row of rows.slice().reverse()) {
          if (row.code !== 'quota-notified' && row.code !== 'quota-approval') continue;
          const ts = Number(row.ts);
          if (!Number.isFinite(ts) || now - ts >= 60000) continue;
          const key = JSON.stringify([row.platform, row.member, row.action, row.code]);
          if (seen.has(key)) continue;
          seen.set(key, now);
          const platform = row.platform === 'bili' ? 'B 站' : '抖音';
          const status = row.code === 'quota-approval' ? '超限，待审批' : '额度或冷却受限，已拦截';
          alerts.push(`${platform} · ${row.member} · ${row.action} ${status}`);
        }
        let newTask = false;
        if (inbox && inbox.ok && 'tasks' in inbox) {
          for (const task of inbox.tasks) {
            if (task.source !== 'real-page-dom' || !['queued','woken','unknown'].includes(task.state) || now-task.updatedMs >= 60000) continue;
            const key = JSON.stringify([task.platform,task.id,task.updatedMs]);
            if (!seen.has(key)) { seen.set(key,now); newTask=true; }
          }
        }
        if (os && (newTask || alerts.length) && !seen.has('os')) {
          seen.set('os', now);
          const invoke = getTauriInvoke();
          if (invoke) void invoke('media_notice').catch(() => notify('Windows 通知不可用，请查看媒体账号'));
        }
        if (alerts.length) notify(alerts[0] + (alerts.length > 1 ? ` 等 ${alerts.length} 项` : '') + '，请查看媒体账号操作记录');
      } catch {
        // The media service can stop between the readiness probe and the request.
      } finally {
        if (!stopped) timer = window.setTimeout(poll, 5000);
      }
    };
    void poll();
    return () => { stopped = true; window.clearTimeout(timer); };
  }, [mediaReady, notify]);

  const gitServiceReady = services.some((s) => s.id === 'git' && s.phase === 'ready');

  useEffect(() => {
    void refreshGitHubStatus();
    const id = window.setInterval(() => void refreshGitHubStatus(), 60000);
    const onFocus = () => void refreshGitHubStatus();
    window.addEventListener('focus', onFocus);
    return () => {
      window.clearInterval(id);
      window.removeEventListener('focus', onFocus);
    };
  }, [refreshGitHubStatus]);

  useEffect(() => {
    if (gitServiceReady) void refreshGitHubStatus();
  }, [gitServiceReady, refreshGitHubStatus]);

  const handleLogoutGitHub = useCallback(async () => {
    const r = await logoutGitHub();
    if (!r.ok) {
      notify(`退出 GitHub 失败：${r.error ?? '未知错误'}`);
      return;
    }
    notify('已退出 GitHub 登录');
    await refreshGitHubStatus();
  }, [notify, refreshGitHubStatus]);

  const handleOfficeFirstScreenReady = useCallback((epoch: number) => {
    officeReadyDoneEpochRef.current = Math.max(officeReadyDoneEpochRef.current, epoch);
    if (officeReadyResolverRef.current && officeReadyResolverRef.current.epoch <= epoch) {
      const resolve = officeReadyResolverRef.current.resolve;
      officeReadyResolverRef.current = null;
      resolve();
    }
  }, []);

  const hydrateFromBackend = useCallback(async (full = false, onFirstScreenReady?: () => void) => {
    const gen = ++hydrateGenRef.current;
    // Probe control /status FIRST so Tauri shell auto-syncs live dataRoot & internal.token before protected calls
    const probe = await probeBackendServices();
    if (gen !== hydrateGenRef.current) return probe;
    setServices(probe.services);
    setExtensions(probe.extensions);
    setLiveInstanceInfo({ instanceId: probe.instanceId, dataRoot: probe.dataRoot });

    // ⚠️ 2026-12-09 修：成员头像/昵称必须跟成员列表一起到，不能晚一步。
    // 原先 profiles 在下面的 if(full) 里才读，而 members 在这里就 setMembers 了
    // —— profilesRef.current 那时还是空 ⇒ 界面先渲染默认头像，
    // 等 profiles 读完再硬切成自定义头像（老大反馈的「闪一下」）。
    // 现在把 readMemberProfiles 并进这批 Promise，members 落地时头像已就位。
    const [msgRes, memRes, taskRes, alertRes, logRes, profs, ctxRes, addr] = await Promise.all([
      fetchOfficeMessages(40),
      fetchOfficeMembers(),
      fetchOfficeTasks(),
      fetchOfficeAlerts(),
      fetchControlLogs(full ? 0 : lastLogSeqRef.current, 200),
      readMemberProfiles(),
      requestBackend<{
        ok?: boolean;
        snapshots?: Array<{
          sessionId?: string;
          used?: number;
          window?: number;
          ratio?: number;
          timestampMs?: number;
        }>;
      }>('office', '/api/context', { timeoutMs: 2500 }).catch(() => ({ ok: false as const, data: null })),
      full ? fetchOfficeAddress() : Promise.resolve(null),
    ]);

    if (gen !== hydrateGenRef.current) return probe;
    if (ctxRes.ok && Array.isArray(ctxRes.data?.snapshots)) {
      const nextCtx: Record<string, ContextRingSample> = {};
      for (const s of ctxRes.data.snapshots) {
        const sid = typeof s?.sessionId === 'string' ? s.sessionId.trim() : '';
        if (!sid) continue;
        nextCtx[sid] = {
          used: typeof s.used === 'number' ? s.used : undefined,
          window: typeof s.window === 'number' ? s.window : undefined,
          ratio: typeof s.ratio === 'number' ? s.ratio : undefined,
          timestampMs: typeof s.timestampMs === 'number' ? s.timestampMs : undefined,
        };
      }
      setContextSnapshots(nextCtx);
      setContextReadFailed(false);
      try {
        window.localStorage.setItem('uc.contextSnapshots.cache.v1', JSON.stringify(nextCtx));
      } catch {
        /* ignore quota / storage errors */
      }
    } else {
      // Keep last known snapshots frozen grey while disconnected/read-failed
      setContextReadFailed(true);
    }

    setBackendLive(probe.live || msgRes.live);

    // 先落 profiles，再落 members —— 顺序反了就是「先默认头像后硬切」
    profilesRef.current = profs;
    setMemberProfiles(profs);

    if (msgRes.live) {
      setMessages((prev) => {
        if (full || prev.length === 0) return msgRes.messages;
        const map = new Map<number, OfficeMessage>();
        for (const m of prev) map.set(m.seq, m);
        for (const m of msgRes.messages) map.set(m.seq, m);
        return Array.from(map.values()).sort((a, b) => a.seq - b.seq);
      });
      if (full) setHasMoreMessages(msgRes.hasMore);
    }

    if (memRes.live && memRes.members.length > 0) {
      setMembers(applyProfilesToMembers(memRes.members, profilesRef.current));
    }
    if (memRes.live) {
      // 即使某次成员列表为空，也更新证据，避免分组陈旧
      setMemberWakeEvidence({ agents: memRes.agentEvidence ?? [], officeOnlineIds: memRes.officeOnlineIds ?? [] });
    }

    if (taskRes.live) {
      setTasks(taskRes.tasks);
    }

    if (alertRes.live) {
      setAlerts(alertRes.alerts);
    }

    if (logRes.live) {
      if (full) {
        setLogs(logRes.lines.length > 0 ? logRes.lines : INITIAL_LOGS);
      } else if (logRes.lines.length > 0) {
        setLogs((prev) => {
          const seen = new Set(prev.map((l) => l.seq));
          const merged = [...prev, ...logRes.lines.filter((l) => !seen.has(l.seq))];
          return merged.slice(-500);
        });
      }
      lastLogSeqRef.current = logRes.lastSeq;
    }

    if (addr) {
      setSettings((prev) => ({ ...prev, address: addr }));
    }

    // 首屏可见的全局数据（成员、头像昵称、上下文环、称呼）已落位，先通知开屏进度条，不阻塞于后台全量图谱
    onFirstScreenReady?.();

    // ⚠️ 2026-12-09 修：运行里程原先只在 full=true 时拉（App.tsx 原来的
    //    fetchMemoryRuntimeMetrics 放在 if (full) 里），而 4 秒轮询走 full=false
    //    ⇒ 「总运行 / 本次开启 / 缓冲进度」永远停在启动那一刻的快照，不自己更新。
    //    这几个接口很轻（/uptime /health /lifecycle /buffer /lifecycle/config），
    //    每次 hydrate 都拉，轮询时也能跟着涨。
    const metricsRes = await fetchMemoryRuntimeMetrics();
    if (gen !== hydrateGenRef.current) return probe;
    if (metricsRes.live) setMemoryMetrics(metricsRes.metrics);

    if (full) {
      const liveMemberIds = memRes.live ? memRes.members.map((m) => m.id) : undefined;
      // ⚠️ 2026-12-09：readMemberProfiles 已挪到上面跟 members 一起拉（避免头像闪一下），
      // 这里不再重复读，profs 直接复用。
      const [permRes, graphRes, instCfg, dotCfg, winPrefs] = await Promise.all([
        fetchPermanentMemos(liveMemberIds),
        // ⚠️ 这里原来传的是 160（旧布局的"总预算"，按 sqrt 分给 20 个类目）。
        //    换成向量布局后这个参数变成 limit，继续传 160 就只剩 160 个节点 ——
        //    用户看到的就是"静态层怎么这么少"。现在传一个足够大的值让后端全给，
        //    后端不传 limit 时本身就默认全量（见 /vector-graph），20000 只是显式表达意图。
        fetchMemoryGraph(20000),
        getInstanceConfig(),
        readDotWakeConfig(),
        readWindowPrefs(),
      ]);

      if (gen !== hydrateGenRef.current) return probe;
      if (permRes.live && permRes.memos.length > 0) setPermanentMemos(permRes.memos);
      // ⚠️ 2026-12-09：记下 git 端口，保存设置时要原样带回（设置页不显示它）。
      if (instCfg?.gitPort) setLiveGitPort(instCfg.gitPort);
      if (graphRes.live && graphRes.nodes.length > 0) {
        setGraphNodes(graphRes.nodes);
        setGraphEdges(graphRes.edges);
      }

      setSettings((prev) => ({
        ...prev,
        ...(instCfg
          ? {
              ports: {
                control: instCfg.controlPort,
                office: instCfg.officePort,
                memory: instCfg.memoryPort,
                media: instCfg.mediaPort ?? 19394,
              },
              dataRoot: instCfg.dataRoot || prev.dataRoot,
            }
          : {}),
        ...(dotCfg ? { dotWake: dotCfg } : {}),
        // ⚠️ 2026-12-09：窗口偏好从 Rust 侧读回来，否则设置页开关重启就回默认。
        ...(winPrefs ? { minimizeToTray: winPrefs.minimizeToTray } : {}),
      }));
    }

    // 同步探活独立公网隧道 uc-tsnet（纯只读 tunnel_status，不拉起进程）
    void refreshTunnelServiceStatus();

    return probe;
  }, [applyProfilesToMembers, refreshTunnelServiceStatus]);

  // 开屏两条光束就是核心服务启动（72%）+ 首屏数据加载（28%）的真实进度；媒体不参与启动等待。
  const bootStart = useRef<{ replayKey: number; promise: ReturnType<typeof ensureDesktopServices> } | null>(null);
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    const deadline = performance.now() + 18_000;
    const core = ['office', 'memory', 'git'];
    const CORE_WEIGHT = 0.72;
    const GLOBAL_DATA_WEIGHT = 0.14;
    const OFFICE_DATA_WEIGHT = 0.14;
    let startupError: string | undefined;
    let activeEpoch = 0;

    if (bootStart.current?.replayKey !== replayKey) {
      bootStart.current = { replayKey, promise: ensureDesktopServices() };
    }
    void bootStart.current.promise.then((result) => { if (!result.ok) startupError = result.error; });

    const poll = async () => {
      const probe = await probeBackendServices();
      if (cancelled) return;
      setServices(probe.services);
      setExtensions(probe.extensions);
      setLiveInstanceInfo({ instanceId: probe.instanceId, dataRoot: probe.dataRoot });
      const ready = probe.services.filter((service) => core.includes(service.id) && service.phase === 'ready').length;
      if (ready === core.length) {
        const nextEpoch = bootHydrateEpochRef.current + 1;
        bootHydrateEpochRef.current = nextEpoch;
        activeEpoch = nextEpoch;

        let globalDone = false;
        let officeDone = activePageRef.current !== 'office';
        const bumpHydration = () => {
          if (cancelled) return;
          const next =
            CORE_WEIGHT +
            (globalDone ? GLOBAL_DATA_WEIGHT : 0) +
            (officeDone ? OFFICE_DATA_WEIGHT : 0);
          setBootProgress((prev) => Math.max(prev, Math.min(1, next)));
        };
        bumpHydration();

        const officePromise = officeDone
          ? Promise.resolve()
          : new Promise<void>((resolve) => {
              if (officeReadyDoneEpochRef.current >= nextEpoch) {
                resolve();
                return;
              }
              officeReadyResolverRef.current = { epoch: nextEpoch, resolve };
            });
        setBootHydrateEpoch(nextEpoch);

        const globalPromise = new Promise<void>((resolve) => {
          let settled = false;
          const finish = () => {
            if (settled) return;
            settled = true;
            resolve();
          };
          void hydrateFromBackend(true, finish).finally(finish);
        });

        const markGlobal = globalPromise.then(() => {
          globalDone = true;
          bumpHydration();
        });
        const markOffice = officePromise.then(() => {
          officeDone = true;
          bumpHydration();
        });

        // 服务已全 ready 后给首屏数据最多 4 秒兜底，避免个别接口慢/失败卡死开屏
        const dataGuard = new Promise<void>((resolve) => {
          timer = window.setTimeout(resolve, 4000);
        });
        await Promise.race([Promise.all([markGlobal, markOffice]), dataGuard]);
        if (timer !== undefined) {
          window.clearTimeout(timer);
          timer = undefined;
        }
        if (cancelled) return;
        setBootProgress(1);
        return;
      }
      if (startupError || performance.now() >= deadline) {
        const missing = probe.services.filter((service) => core.includes(service.id) && service.phase !== 'ready').map((service) => service.label);
        notify(`未能启动：${missing.join('、')}${startupError ? `（${startupError}）` : ''}`);
        setBootFailed(true); // 不伪造 100%，仍可进入工作区重试
        void hydrateFromBackend(true);
        return;
      }
      const servicesRatio = Math.min(1, (ready + (probe.live ? 0.35 : 0)) / core.length);
      setBootProgress((prev) => Math.max(prev, servicesRatio * CORE_WEIGHT));
      timer = window.setTimeout(() => void poll(), 400);
    };
    void poll();
    return () => {
      cancelled = true;
      if (timer !== undefined) window.clearTimeout(timer);
      if (activeEpoch > 0 && officeReadyResolverRef.current?.epoch === activeEpoch) {
        officeReadyResolverRef.current = null;
      }
    };
  }, [replayKey, hydrateFromBackend, notify]);

  // Periodic lightweight sync with live Rust services (4s interval)
  useEffect(() => {
    const id = window.setInterval(() => {
      void hydrateFromBackend(false);
    }, 4000);
    return () => window.clearInterval(id);
  }, [hydrateFromBackend]);

  const handleReplaySplash = useCallback(() => {
    setWorkspaceEntered(false);
    setLogoLanded(false);
    setBootProgress(0);
    setBootFailed(false);
    setActivePage('office');
    setReplayKey((k) => k + 1);
  }, []);

  const handleRestartService = useCallback(
    async (id: ServiceId) => {
      if (id === 'tunnel') {
        const starting = tunnelService.phase === 'stopped';
        notify(starting ? '正在开启公网隧道…' : '正在重启公网隧道…');
        try {
          if (!starting) {
            await setTunnelEnabled(false);
          }
          await setTunnelEnabled(true);
          await refreshTunnelServiceStatus();
          setTunnelSyncSeq((n) => n + 1);
          notify(starting ? '已开启公网隧道' : '已重启公网隧道');
        } catch (e) {
          notify(`公网隧道操作失败：${e instanceof Error ? e.message : String(e)}`);
        }
        return;
      }
      const label = id === 'vr-garden' ? 'VR 花园' : id;
      notify(`正在${id === 'vr-garden' ? '启动/重启' : '重启'} ${label}…`);
      const res = await restartService(id);
      if (res.ok) {
        notify(`${label} 已就绪`);
        void hydrateFromBackend(false);
      } else {
        notify(res.error || `${label} 操作失败（请确认控制面已启动）`);
      }
    },
    [notify, hydrateFromBackend, refreshTunnelServiceStatus, tunnelService.phase],
  );

  const handleStopService = useCallback(
    async (id: ServiceId) => {
      if (id === 'control') {
        notify('控制面不可单独关闭');
        return;
      }
      if (id === 'tunnel') {
        notify('正在关闭公网隧道…');
        try {
          await setTunnelEnabled(false);
          await refreshTunnelServiceStatus();
          setTunnelSyncSeq((n) => n + 1);
          notify('已关闭公网隧道');
        } catch (e) {
          notify(`关闭公网隧道失败：${e instanceof Error ? e.message : String(e)}`);
        }
        return;
      }
      const label = services.find((s) => s.id === id)?.label ?? (id === 'vr-garden' ? 'VR 花园' : id);
      notify(`正在停止 ${label}…`);
      const res = id === 'vr-garden'
        ? await controlGardenExtension('stop')
        : await stopService(id);
      if (res.ok) {
        notify(`${label} 已停止`);
        void hydrateFromBackend(false);
      } else {
        notify(res.error || `停止 ${label} 失败`);
      }
    },
    [notify, hydrateFromBackend, refreshTunnelServiceStatus, services],
  );

  const handleEnsureAllServices = useCallback(async () => {
    // ⚠️ 不自动拉起公网隧道 uc-tsnet，避免扩大公网暴露。
    notify('正在拉起托管服务…');
    const res = await ensureAllServices();
    if (res.ok) {
      notify('已拉起全部核心服务');
      void hydrateFromBackend(true);
    } else {
      notify(res.error || '无法连接控制面（请先启动 console-supervisor）');
    }
  }, [notify, hydrateFromBackend]);

  const handleStopAllServices = useCallback(async () => {
    notify('正在停止托管服务…');
    if (tunnelService.phase !== 'stopped') {
      try {
        await setTunnelEnabled(false);
        await refreshTunnelServiceStatus();
        setTunnelSyncSeq((n) => n + 1);
      } catch {
        // ignore tunnel stop error and continue stopping core services
      }
    }
    const res = await stopAllServices();
    if (res.ok) {
      notify('已停止托管服务');
      void hydrateFromBackend(false);
    } else {
      notify(res.error || '停止服务失败（请确认控制面在线）');
    }
  }, [notify, hydrateFromBackend, refreshTunnelServiceStatus, tunnelService.phase]);

  const handleSendMessage = useCallback(
    // 乐观追加本机消息，消除发送延迟感；成功由 hydrateFromBackend 无缝替换为后端真 seq，
    // 在线发送失败时撤回乐观消息并返回 'failed' 供 OfficePage 回填草稿。
    async (
      text: string,
      to: string[],
      task?: TaskAssignPayload,
      images?: OfficeImageAttachment[],
    ): Promise<'sent' | 'local' | 'failed'> => {
      const now = new Date().toTimeString().slice(0, 5);
      const body = task ? task.note || task.title : text;
      const optimisticId = `optimistic-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
      const optimisticText = task
        ? `[任务 · ${task.title} · ${task.timeoutMinutes}分钟]\n${body}`
        : body;

      setMessages((prev) => {
        const nextSeq = (prev[prev.length - 1]?.seq ?? 1240) + 1;
        return [
          ...prev,
          {
            seq: nextSeq,
            id: optimisticId,
            source: 'boss',
            sourceName: settings.address || '用户',
            to,
            type: task ? 'task.assign' : 'chat.message',
            text: optimisticText,
            images: images && images.length > 0 ? images : undefined,
            time: now,
            isBoss: true,
          },
        ];
      });

      const res = await sendOfficeMessage(
        body,
        to,
        Boolean(task),
        task ? { title: task.title, timeoutMinutes: task.timeoutMinutes } : undefined,
        images,
      );

      if (res.ok) {
        if (task) {
          const assigneeName = members.find((m) => m.id === task.assigneeId)?.name ?? task.assigneeId;
          notify(`已派发任务给 ${assigneeName}`);
        }
        void hydrateFromBackend(false);
        return 'sent';
      }

      if (!backendLive) {
        notify(`办公室离线，消息仅本地暂存（${res.error || '未连接'}）`);
        return 'local';
      } else {
        setMessages((prev) => prev.filter((m) => m.id !== optimisticId));
        notify(`发送失败：${res.error || '未知错误'}`);
        return 'failed';
      }
    },
    [backendLive, hydrateFromBackend, members, notify, settings.address],
  );

  const handleUpdateMemberAvatar = useCallback(
    async (memberId: OfficeMember['id'] | 'boss', dataUrl: string | null) => {
      const nextProfiles: MemberProfileMap = { ...profilesRef.current };
      if (dataUrl) {
        const saved = await saveMemberAvatar(memberId, dataUrl);
        nextProfiles[memberId] = {
          ...(nextProfiles[memberId] ?? {}),
          avatarDataUrl: saved.dataUrl,
        };
        await writeMemberProfiles(nextProfiles);
        profilesRef.current = nextProfiles;
        setMemberProfiles(nextProfiles);
        setMembers((prev) => applyProfilesToMembers(prev, nextProfiles));
        notify('头像已保存至本地数据目录');
      } else {
        await clearMemberAvatar(memberId);
        nextProfiles[memberId] = {
          ...(nextProfiles[memberId] ?? {}),
          avatarDataUrl: undefined,
        };
        await writeMemberProfiles(nextProfiles);
        profilesRef.current = nextProfiles;
        setMemberProfiles(nextProfiles);
        setMembers((prev) =>
          prev.map((m) => (m.id === memberId ? { ...m, avatarUrl: undefined } : m)),
        );
        notify('已恢复默认头像');
      }
    },
    [applyProfilesToMembers, notify],
  );

  const handleUpdateMemberNick = useCallback(
    async (memberId: OfficeMember['id'] | 'boss', nick: string) => {
      const clean = nick.trim();
      if (!clean) return;
      if (memberId === 'boss') {
        setSettings((prev) => ({ ...prev, address: clean }));
        const res = await saveOfficeAddress(clean);
        notify(res.ok ? `已更新称呼为「${clean}」` : `称呼已本地更新（办公室离线）`);
        return;
      }
      const nextProfiles: MemberProfileMap = {
        ...profilesRef.current,
        [memberId]: {
          ...(profilesRef.current[memberId] ?? {}),
          nick: clean,
        },
      };
      profilesRef.current = nextProfiles;
      setMemberProfiles(nextProfiles);
      setMembers((prev) => applyProfilesToMembers(prev, nextProfiles));
      await writeMemberProfiles(nextProfiles);
      const res = await updateAgentNick(memberId, clean);
      notify(res.ok ? `已将昵称更新为「${clean}」` : `昵称已保存本地（控制面同步：${res.error || '离线'}）`);
    },
    [applyProfilesToMembers, notify],
  );

  const handleLoadMoreMessages = useCallback(async () => {
    const firstSeq = messages[0]?.seq;
    if (!firstSeq || firstSeq <= 1) {
      setHasMoreMessages(false);
      notify('已到达最早消息');
      return;
    }
    const res = await fetchOfficeMessages(30, firstSeq);
    if (res.live) {
      if (res.messages.length === 0) {
        setHasMoreMessages(false);
        notify('没有更早的消息了');
      } else {
        setMessages((prev) => {
          const seen = new Set(prev.map((m) => m.seq));
          const older = res.messages.filter((m) => !seen.has(m.seq));
          return [...older, ...prev].sort((a, b) => a.seq - b.seq);
        });
        setHasMoreMessages(res.hasMore);
        notify(`已加载 ${res.messages.length} 条更早消息`);
      }
    } else {
      notify('办公室服务未连接，无法拉取历史账本');
    }
  }, [messages, notify]);

  const handleMemberAction = useCallback(
    async (memberId: OfficeMember['id'], action: 'wake' | 'status' | 'kick' | 'bind' | 'unbind') => {
      const target = members.find((m) => m.id === memberId);
      if (!target) return;
      if (action === 'kick') {
        const res = await kickOfficeMember(memberId);
        notify(res.ok ? `已将 ${target.name} 断开下线` : `断开失败：${res.error || '离线'}`);
        if (res.ok) void hydrateFromBackend(false);
      } else if (action === 'wake') {
        const res = await wakeOfficeMember(memberId);
        notify(res.ok ? `已发送唤醒给 ${target.name}` : `唤醒失败：${res.error || '离线'}`);
        if (res.ok) void hydrateFromBackend(false);
      } else if (action === 'bind') {
        const sessionId = target.sessionId || `uc-session-${memberId}`;
        const res = await setOfficeBinding(memberId, sessionId);
        notify(res.ok ? `已为 ${target.name} 绑定办公会话` : `绑定失败：${res.error || '离线'}`);
        if (res.ok) void hydrateFromBackend(false);
      } else if (action === 'unbind') {
        const res = await clearOfficeBinding(memberId);
        notify(res.ok ? `已解除 ${target.name} 的办公绑定` : `解绑失败：${res.error || '离线'}`);
        if (res.ok) void hydrateFromBackend(false);
      } else {
        notify(`${target.name} · ${target.mood.label} · ${target.sessionId || '未绑定会话'}`);
      }
    },
    [hydrateFromBackend, members, notify],
  );

  const handleBindSession = useCallback(
    async (
      memberId: OfficeMember['id'],
      sessionId: string,
      workspace?: string,
      purpose: 'office' | 'garden' | 'media' = 'office',
    ): Promise<boolean> => {
      const target = members.find((m) => m.id === memberId);
      const res = await setOfficeBinding(memberId, sessionId, workspace, purpose);
      const labelMap = { office: '办公室', garden: '花园', media: '媒体' };
      const synced = res.syncedPurposes && res.syncedPurposes.length > 1;
      notify(
        res.ok
          ? synced
            ? `已为 ${target?.name || memberId} 同步绑定办公室 / 花园 / 媒体会话 ${sessionId.slice(0, 12)}`
            : `已为 ${target?.name || memberId} 绑定${labelMap[purpose]}会话 ${sessionId.slice(0, 12)}`
          : `绑定失败：${res.error || '离线'}`,
      );
      if (res.ok) void hydrateFromBackend(false);
      return res.ok;
    },
    [hydrateFromBackend, members, notify],
  );

  const handleTaskAction = useCallback(
    // ⚠️ 2026-12-09 修：改派必须由调用方指定目标成员（targetMemberId）。
    // 原先这里是 `pool[(curIdx + 1) % pool.length]` —— 点一下「改派」就把任务
    // 盲转给成员列表里的下一个人，用户没有任何选择余地，误点即误转。
    // 现在 OfficePage 弹成员选择器，选定谁就传谁；不传则明确报错而不是猜一个。
    async (taskId: string, action: 'reassign' | 'over', targetMemberId?: string) => {
      if (action === 'over') {
        const res = await closeOfficeTask(taskId);
        if (res.ok) {
          setTasks((prev) => prev.map((t) => (t.id === taskId ? { ...t, status: 'done' as const } : t)));
          notify(`任务 ${taskId} 已收口`);
        } else {
          notify(`收口失败：${res.error || '离线'}`);
        }
      } else {
        const target = members.find((m) => m.id === targetMemberId);
        if (!target) {
          notify('改派已取消：没有指定目标成员');
          return;
        }
        const res = await reassignOfficeTask(taskId, target.id);
        if (res.ok) {
          notify(`已将任务 ${taskId} 改派给 ${target.name}`);
          void hydrateFromBackend(false);
        } else {
          notify(`改派失败：${res.error || '离线'}`);
        }
      }
    },
    [hydrateFromBackend, members, notify],
  );

  const handleAckAlert = useCallback(
    async (subId: string) => {
      const res = await ackOfficeAlert(subId);
      if (res.ok || !backendLive) {
        setAlerts((prev) => prev.filter((a) => a.subId !== subId));
        notify(res.ok ? '已确认告警' : '已本地移除（办公室离线）');
      } else {
        notify(`确认告警失败：${res.error || '未知错误'}`);
      }
    },
    [backendLive, notify],
  );

  const handleSaveSettings = useCallback(
    // ⚠️ 2026-12-09 修：逐项收集真实结果，失败如实报告。
    // 原先先 setSettings(next) 乐观落状态，然后 setInstanceConfig / saveOfficeAddress /
    // setOfficeDebug / writeDotWakeConfig 的返回值全被忽略，
    // 而 SettingsPage 那边无条件提示「设置已保存」—— 写盘失败用户也以为成功了。
    // 返回失败清单；部分成功只同步实际成功项，草稿留在页面。
    async (next: AppSettings): Promise<string[]> => {
      const failed: string[] = [];
      const inst = await setInstanceConfig({
        controlPort: next.ports.control,
        officePort: next.ports.office,
        memoryPort: next.ports.memory,
        mediaPort: next.ports.media,
        // ⚠️ 2026-12-09：gitPort 必须原样带回。设置页不显示它（Git 板块默认启、端口由环境变量定），
        // 但这里若漏掉，set_instance_config 写回去的 config 就缺字段 ——
        // 后端 resolve_service_port("git") 拿不到端口，Git 页会空。
        gitPort: liveGitPort ?? 19398,
        dataRoot: next.dataRoot,
        modelsRoot: next.dataRoot.replace(/data$/i, 'models'),
      });
      // 实例切换失败时不可把后续设置写给旧实例。
      if (!inst) return ['实例配置（端口/数据目录），其余设置未写入'];
      const [addr, dbg, dotWake, winPrefs] = await Promise.all([
        saveOfficeAddress(next.address),
        setOfficeDebug(next.debugMode),
        writeDotWakeConfig(next.dotWake),
        // ⚠️ 2026-12-09：关窗口行为由 Rust 侧读 desktop/window-prefs.json 决定，
        // 这里不写盘的话开关还是形同虚设。写失败同样进失败清单，不能假装成功。
        writeWindowPrefs(next.minimizeToTray),
      ]);
      if (!addr?.ok) failed.push('办公室称呼');
      if (!dbg?.ok) failed.push('调试模式');
      if (!dotWake) failed.push('远程成员邮件唤醒');
      const dotReadback = dotWake ? await readDotWakeConfig() : null;
      if (dotWake && !dotReadback) failed.push('远程成员邮件唤醒回读（已写入）');
      if (!winPrefs) failed.push('关闭最小化到托盘');
      if (failed.length > 0) {
        // 部分保存失败时保留草稿，但同步已成功项，避免界面与磁盘状态脱节（M6-P1-3）
        setSettings((prev) => ({
          ...prev,
          ports: { control: inst.controlPort, office: inst.officePort, memory: inst.memoryPort, media: inst.mediaPort ?? 19394 },
          dataRoot: inst.dataRoot,
          ...(dotReadback ? { dotWake: dotReadback } : {}),
          ...(addr?.ok ? { address: next.address } : {}),
          ...(dbg?.ok ? { debugMode: next.debugMode } : {}),
          ...(winPrefs ? { minimizeToTray: next.minimizeToTray } : {}),
        }));
        return failed;
      }
      setSettings({ ...next, ...(dotReadback ? { dotWake: dotReadback } : {}) });
      lastLogSeqRef.current = 0;
      await hydrateFromBackend(true);
      return [];
    },
    [hydrateFromBackend, liveGitPort],
  );

  const memberEvidence = useMemo(
    () =>
      buildMemberEvidenceMap(
        memberWakeEvidence.agents,
        members.map((m) => ({ id: m.id, online: m.online, wakeMethods: m.wakeMethods })),
        settings.dotWake.targets ?? [],
      ),
    [memberWakeEvidence.agents, members, settings.dotWake.targets],
  );

  const fetchUsageReports = useCallback(async () => {
    try {
      const res = await requestBackend<{ ok?: boolean; reports?: AgentUsageSummary[] }>(
        'office',
        '/api/usage',
        { timeoutMs: 3000 },
      );
      if (res.ok && Array.isArray(res.data?.reports)) {
        setUsageByAgent(res.data.reports);
      }
    } catch {
      /* keep previous usage reports */
    }
  }, []);

  useEffect(() => {
    if (activePage !== 'usage') return;
    void fetchUsageReports();
  }, [activePage, fetchUsageReports]);

  const vrExtension = extensions.find((e) => e.id === 'vr-garden' && e.installed);
  const hasVrGarden = Boolean(vrExtension);
  const vrService = services.find((s) => s.id === 'vr-garden');

  useEffect(() => {
    if (!hasVrGarden && activePage === 'vr-garden') {
      setActivePage('office');
    }
  }, [hasVrGarden, activePage]);

  const navServices = useMemo(() => [...services, tunnelService], [services, tunnelService]);

  return (
    <div className={workspaceEntered ? 'workspace-entered' : ''} style={{ width: '100%', height: '100%' }}>
      <div className="ambient-backlight" />
      <WindowTitlebar
        resolvedTheme={resolvedTheme}
        onToggleTheme={() => handleThemeChange(resolvedTheme === 'light' ? 'dark' : 'light')}
      />
      {/*
        ⭐ UC 折叠动画 + 常驻粒子网格背景。
        ⚠️ 不能卸载：`done` 之后这层 canvas 显示的是整个工作区**背景**网格
           （鼠标靠近会有聚光效果），卸掉就没背景了。
           性能问题在组件内部解决（静止时退出 RAF，指针靠近才重画）。
      */}
      <UcSplashAndDots
        bootProgress={bootProgress}
        bootFailed={bootFailed}
        replayKey={replayKey}
        onboardingMode={onboardingMode}
        onboardingRevealRef={wizardRevealRef}
        audioReactive={audioReactive}
        animationsEnabled={animationsEnabled}
        onOnboardingReveal={() => {
          setWizardFromSplash(true);
          setQuickStartOpen(true);
        }}
        onWorkspaceEnter={() => setWorkspaceEntered(true)}
        onLogoLanded={() => setLogoLanded(true)}
      />

      <LeftNavIsland
        activePage={activePage}
        onSelectPage={setActivePage}
        collapsed={navCollapsed}
        onToggleCollapse={() => setNavCollapsed((v) => !v)}
        logoVisible={logoLanded}
        onReplaySplash={handleReplaySplash}
        services={navServices}
        hasVrGarden={hasVrGarden}
        instanceId={liveInstanceInfo.instanceId}
        dataRoot={liveInstanceInfo.dataRoot}
        bossName={settings.address || '用户'}
        ghStatus={ghStatus}
        onOpenGitHubLogin={() => setGhLoginOpen(true)}
        onLogoutGitHub={handleLogoutGitHub}
        onRestartService={handleRestartService}
        onStopService={handleStopService}
        onEnsureAllServices={handleEnsureAllServices}
        onStopAllServices={handleStopAllServices}
        updateAvailable={updateAvailable}
        updateVersion={updateInfo?.latestVersion}
        onOpenUpdate={() => setUpdateModalOpen(true)}
        onOverlayOpenChange={setNavOverlayOpen}
      />

      {activePage === 'office' && (
        <OfficePage
          entered={workspaceEntered}
          bootHydrateEpoch={bootHydrateEpoch}
          onFirstScreenReady={handleOfficeFirstScreenReady}
          navCollapsed={navCollapsed}
          bossName={settings.address || '用户'}
          bossAvatarUrl={
            ghStatus?.loggedIn && ghStatus.login
              ? `https://github.com/${encodeURIComponent(ghStatus.login)}.png?size=96`
              : memberProfiles.boss?.avatarDataUrl
          }
          bossAvatarFallbackUrl={memberProfiles.boss?.avatarDataUrl}
          bossAvatarFromGitHub={Boolean(ghStatus?.loggedIn && ghStatus.login)}
          members={members}
          memberEvidence={memberEvidence}
          contextSnapshots={contextSnapshots}
          contextReadFailed={contextReadFailed}
          messages={messages}
          tasks={tasks}
          alerts={alerts}
          onSendMessage={handleSendMessage}
          hasMoreMessages={hasMoreMessages}
          onLoadMore={handleLoadMoreMessages}
          onAckAlert={handleAckAlert}
          onMemberAction={handleMemberAction}
          onBindSession={handleBindSession}
          onUpdateMemberAvatar={handleUpdateMemberAvatar}
          onUpdateMemberNick={handleUpdateMemberNick}
          onTaskAction={handleTaskAction}
          onJumpMemberPermanent={(memberId) => {
            setMemoryJumpMember(memberId);
            setActivePage('memory');
          }}
          onNotify={notify}
        />
      )}

      {activePage === 'memory' && (
        <MemoryPage
          navCollapsed={navCollapsed}
          initialPermanentMember={memoryJumpMember}
          members={members}
          permanentMemos={permanentMemos}
          graphNodes={graphNodes}
          graphEdges={graphEdges}
          runtimeMetrics={memoryMetrics}
          onUpdateRuntimeMetrics={setMemoryMetrics}
          onNotify={notify}
        />
      )}

      {activePage === 'media' && (
        <MediaPage
          address={settings.address}
          overlayBlocked={
            quickStartOpen ||
            ghLoginOpen ||
            updateModalOpen ||
            !workspaceEntered ||
            (!/Windows/i.test(navigator.userAgent) && (navOverlayOpen || ctxMenuOpen))
          }
          navCollapsed={navCollapsed}
          members={members}
          onNotify={notify}
        />
      )}

      {browserMounted && (
        <PageErrorBoundary label="浏览器">
          <BrowserPage
            active={activePage === 'browser'}
            navCollapsed={navCollapsed}
            overlayBlocked={
              quickStartOpen ||
              ghLoginOpen ||
              updateModalOpen ||
              !workspaceEntered ||
              (!/Windows/i.test(navigator.userAgent) && (navOverlayOpen || ctxMenuOpen))
            }
            onNotify={notify}
          />
        </PageErrorBoundary>
      )}

      {activePage === 'tunnel' && (
        <PageErrorBoundary label="公网隧道">
          <TunnelPage
            navCollapsed={navCollapsed}
            syncSeq={tunnelSyncSeq}
            onTunnelStateChange={() => void refreshTunnelServiceStatus()}
            onNotify={notify}
          />
        </PageErrorBoundary>
      )}

      {activePage === 'usage' && (
        <PageErrorBoundary label="用量">
          <UsagePage
            navCollapsed={navCollapsed}
            members={members}
            memberEvidence={memberEvidence}
            usageByAgent={usageByAgent}
            contextSnapshots={contextSnapshots}
            contextReadFailed={contextReadFailed}
            onRefreshUsage={async () => {
              await Promise.all([fetchUsageReports(), hydrateFromBackend(false)]);
            }}
            onNotify={notify}
          />
        </PageErrorBoundary>
      )}

      {activePage === 'git' && (
        <PageErrorBoundary label="Git 画布">
          <GitPage
            navCollapsed={navCollapsed}
            onNotify={notify}
            bossName={settings.address || '用户'}
            members={members}
            ghStatus={ghStatus}
            onRefreshGitHub={refreshGitHubStatus}
          />
        </PageErrorBoundary>
      )}

      {activePage === 'vr-garden' && hasVrGarden && (
        <PageErrorBoundary label="VR 花园">
          <VrGardenPage
            navCollapsed={navCollapsed}
            members={members}
            bossName={settings.address || '用户'}
            resolvedTheme={resolvedTheme}
            vrService={vrService}
            vrExtension={vrExtension}
            memberEvidence={memberEvidence}
            ghStatus={ghStatus}
            onRefreshServices={async () => {
              await hydrateFromBackend(false);
            }}
            onNotify={notify}
          />
        </PageErrorBoundary>
      )}

      {activePage === 'logs' && (
        <LogsPage
          navCollapsed={navCollapsed}
          hasVrGarden={hasVrGarden}
          logs={logs}
          onClearLogs={() => setLogs([])}
          onAppendLog={(entry) =>
            setLogs((prev) => [...prev, { ...entry, seq: ++localLogSeqRef.current }])
          }
          onNotify={notify}
        />
      )}

      {activePage === 'settings' && (
        <SettingsPage
          navCollapsed={navCollapsed}
          settings={settings}
          liveInstanceId={liveInstanceInfo.instanceId}
          liveDataRoot={liveInstanceInfo.dataRoot}
          onSaveSettings={handleSaveSettings}
          onThemeChange={handleThemeChange}
          animationsEnabled={animationsEnabled}
          onAnimationsChange={handleAnimationsChange}
          audioReactive={audioReactive}
          onAudioReactiveChange={handleAudioReactiveChange}
          onOpenQuickStart={() => {
            setWizardFromSplash(false);
            setQuickStartOpen(true);
          }}
          onNotify={notify}
        />
      )}

      <QuickStartModal
        open={quickStartOpen}
        fromSplash={wizardFromSplash}
        revealRef={wizardFromSplash ? wizardRevealRef : undefined}
        onClose={() => {
          setQuickStartOpen(false);
          setWizardFromSplash(false);
          try {
            window.localStorage.setItem('uc.quickstart.seen.v8', '1');
          } catch {
            // ignore storage errors
          }
          if (onboardingMode) {
            setOnboardingMode(false);
          }
        }}
        onNotify={notify}
      />

      <GitHubLoginModal
        open={ghLoginOpen}
        status={ghStatus}
        onClose={() => setGhLoginOpen(false)}
        onLoggedIn={(login) => {
          setGhLoginOpen(false);
          notify(`已登录 GitHub：${login || '账号已就绪'}`);
          void refreshGitHubStatus();
        }}
      />

      <UpdateModal
        open={updateModalOpen}
        updateInfo={updateInfo}
        checking={updateChecking}
        onClose={() => setUpdateModalOpen(false)}
        onRecheck={async () => {
          await runUpdateCheck(true);
        }}
        onIgnoreVersion={(ver) => {
          setIgnoredUpdateVersion(ver);
          setIgnoredUpdateVersionState(ver);
          notify(`已忽略 v${ver} 更新提示`);
        }}
      />

      {toast && (
        <div
          key={toast.id}
          className="uc-toast"
          data-tone={toast.tone}
          role="status"
          aria-live="polite"
          onClick={() => setToast(null)}
          title="点击关闭"
        >
          <span className="uc-toast-dot" aria-hidden="true" />
          <span>{toast.text}</span>
        </div>
      )}
      <CustomContextMenu onNotify={notify} />
    </div>
  );
}
