import { useCallback, useEffect, useRef, useState } from 'react';
import {
  ackOfficeAlert,
  clearMemberAvatar,
  clearOfficeBinding,
  closeOfficeTask,
  ensureAllServices,
  fetchControlLogs,
  fetchHandoverItems,
  fetchMediaState,
  fetchMemoryGraph,
  fetchMemoryRuntimeMetrics,
  fetchOfficeAddress,
  fetchOfficeAlerts,
  fetchOfficeMembers,
  fetchOfficeMessages,
  fetchOfficeTasks,
  fetchPermanentMemos,
  fetchPoolItems,
  getInstanceConfig,
  INITIAL_LOGS,
  INITIAL_MEDIA,
  INITIAL_SETTINGS,
  kickOfficeMember,
  probeBackendServices,
  readDotWakeConfig,
  readMemberProfiles,
  reassignOfficeTask,
  restartService,
  saveClosingReminder,
  saveMemberAvatar,
  saveOfficeAddress,
  sendOfficeMessage,
  setInstanceConfig,
  setOfficeBinding,
  setOfficeDebug,
  stopAllServices,
  updateAgentNick,
  wakeOfficeMember,
  writeDotWakeConfig,
  writeMemberProfiles,
} from './api/client';
import type {
  AppSettings,
  GraphMemoryEdge,
  GraphMemoryNode,
  HandoverItem,
  LogEntry,
  MediaState,
  MemberProfileMap,
  MemoryRuntimeMetrics,
  NavPage,
  OfficeAlert,
  OfficeImageAttachment,
  OfficeMember,
  OfficeMessage,
  OfficeTask,
  PermanentMemo,
  PoolMemoryItem,
  ServiceId,
  ServiceStatusItem,
} from './api/types';
import { CustomContextMenu } from './components/ContextMenu';
import { LeftNavIsland } from './components/LeftNavIsland';
import { QuickStartModal } from './components/QuickStartModal';
import { UcSplashAndDots } from './components/UcSplashAndDots';
import { WindowTitlebar } from './components/WindowTitlebar';
import { LogsPage } from './pages/LogsPage';
import { MediaPage } from './pages/MediaPage';
import { MemoryPage } from './pages/MemoryPage';
import { OfficePage, type TaskAssignPayload } from './pages/OfficePage';
import { SettingsPage } from './pages/SettingsPage';
import { applyThemeToDom, loadSavedTheme, saveAndApplyTheme, type ThemePreference } from './styles/theme';

export function App() {
  const [activePage, setActivePage] = useState<NavPage>('office');
  const [navCollapsed, setNavCollapsed] = useState(false);

  // Splash & Boot Progress State (dual white beams act as real backend boot progress)
  const [bootProgress, setBootProgress] = useState(0);
  const [replayKey, setReplayKey] = useState(0);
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
    { id: 'bili', label: 'B站', phase: 'starting', port: 19394 },
    { id: 'douyin', label: '抖音', phase: 'stopped', port: 19396 },
  ]);
  const [backendLive, setBackendLive] = useState(false);
  const [liveInstanceInfo, setLiveInstanceInfo] = useState<{ instanceId?: string; dataRoot?: string }>({});
  const [memberProfiles, setMemberProfiles] = useState<MemberProfileMap>({});
  const [members, setMembers] = useState<OfficeMember[]>([]);
  const [messages, setMessages] = useState<OfficeMessage[]>([]);
  const [hasMoreMessages, setHasMoreMessages] = useState(false);
  const [tasks, setTasks] = useState<OfficeTask[]>([]);
  const [alerts, setAlerts] = useState<OfficeAlert[]>([]);
  const [permanentMemos, setPermanentMemos] = useState<PermanentMemo[]>([]);
  const [graphNodes, setGraphNodes] = useState<GraphMemoryNode[]>([]);
  const [graphEdges, setGraphEdges] = useState<GraphMemoryEdge[]>([]);
  const [poolItems, setPoolItems] = useState<PoolMemoryItem[]>([]);
  const [handoverItems, setHandoverItems] = useState<HandoverItem[]>([]);
  const [memoryMetrics, setMemoryMetrics] = useState<MemoryRuntimeMetrics>({
    totalHours: 0,
    sessionMs: 0,
    effectiveHours: 0,
    bufferTotal: 0,
    sinkPct: 30,
    refineNoteCount: 100,
  });
  const [media, setMedia] = useState<MediaState>(INITIAL_MEDIA);
  const [logs, setLogs] = useState<LogEntry[]>(INITIAL_LOGS);
  const [settings, setSettings] = useState<AppSettings>(() => ({
    ...INITIAL_SETTINGS,
    theme: loadSavedTheme(),
  }));
  const [resolvedTheme, setResolvedTheme] = useState<'dark' | 'light'>(() =>
    applyThemeToDom(loadSavedTheme()),
  );
  const [settingsFocus, setSettingsFocus] = useState<'dotWake' | null>(null);
  const [memoryJumpMember, setMemoryJumpMember] = useState<OfficeMember['id'] | null>(null);
  const [toast, setToast] = useState<string | null>(null);

  const lastLogSeqRef = useRef(0);
  const profilesRef = useRef<MemberProfileMap>({});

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
    setToast(msg);
  }, []);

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
    setResolvedTheme(saveAndApplyTheme(nextTheme));
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 2600);
    return () => window.clearTimeout(t);
  }, [toast]);

  const hydrateFromBackend = useCallback(async (full = false) => {
    // Probe control /status FIRST so Tauri shell auto-syncs live dataRoot & internal.token before protected calls
    const probe = await probeBackendServices();
    setServices(probe.services);
    setLiveInstanceInfo({ instanceId: probe.instanceId, dataRoot: probe.dataRoot });

    const [msgRes, memRes, taskRes, alertRes, logRes] = await Promise.all([
      fetchOfficeMessages(40),
      fetchOfficeMembers(),
      fetchOfficeTasks(),
      fetchOfficeAlerts(),
      fetchControlLogs(full ? 0 : lastLogSeqRef.current, 200),
    ]);

    setBackendLive(probe.live || msgRes.live);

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

    if (full) {
      const liveMemberIds = memRes.live ? memRes.members.map((m) => m.id) : undefined;
      const [permRes, graphRes, poolRes, handoverRes, metricsRes, mediaRes, instCfg, addr, dotCfg, profs] = await Promise.all([
        fetchPermanentMemos(liveMemberIds),
        // ⚠️ 这里原来传的是 160（旧布局的"总预算"，按 sqrt 分给 20 个类目）。
        //    换成向量布局后这个参数变成 limit，继续传 160 就只剩 160 个节点 ——
        //    用户看到的就是"静态层怎么这么少"。现在传一个足够大的值让后端全给，
        //    后端不传 limit 时本身就默认全量（见 /vector-graph），20000 只是显式表达意图。
        fetchMemoryGraph(20000),
        fetchPoolItems(300),
        fetchHandoverItems(),
        fetchMemoryRuntimeMetrics(),
        fetchMediaState(),
        getInstanceConfig(),
        fetchOfficeAddress(),
        readDotWakeConfig(),
        readMemberProfiles(),
      ]);

      profilesRef.current = profs;
      setMemberProfiles(profs);
      setMembers((prev) => applyProfilesToMembers(prev, profs));

      if (permRes.live && permRes.memos.length > 0) setPermanentMemos(permRes.memos);
      if (graphRes.live && graphRes.nodes.length > 0) {
        setGraphNodes(graphRes.nodes);
        setGraphEdges(graphRes.edges);
      }
      if (poolRes.live) setPoolItems(poolRes.items);
      if (handoverRes.live) setHandoverItems(handoverRes.items);
      if (metricsRes.live) setMemoryMetrics(metricsRes.metrics);
      if (mediaRes.live) {
        setMedia((prev) => ({
          bili: mediaRes.media.bili ?? prev.bili,
          douyin: mediaRes.media.douyin ?? prev.douyin,
        }));
      }

      setSettings((prev) => ({
        ...prev,
        ...(instCfg
          ? {
              ports: {
                control: instCfg.controlPort,
                office: instCfg.officePort,
                memory: instCfg.memoryPort,
                bili: instCfg.biliPort,
                douyin: instCfg.douyinPort,
              },
              dataRoot: instCfg.dataRoot || prev.dataRoot,
            }
          : {}),
        ...(addr ? { address: addr } : {}),
        ...(dotCfg ? { dotWake: dotCfg } : {}),
      }));
    }

    return probe;
  }, []);

  // Run backend startup probe and drive the dual-beam progress bar monotonically
  useEffect(() => {
    let cancelled = false;
    const timers: number[] = [];
    const advance = (v: number) => {
      if (!cancelled) setBootProgress((prev) => Math.max(prev, v));
    };

    advance(0.22);
    timers.push(window.setTimeout(() => advance(0.55), 220));
    timers.push(window.setTimeout(() => advance(0.84), 520));
    timers.push(window.setTimeout(() => advance(1), 980));

    hydrateFromBackend(true).then(() => {
      if (cancelled) return;
      advance(0.9);
      timers.push(window.setTimeout(() => advance(1), 220));
    });

    return () => {
      cancelled = true;
      timers.forEach((id) => window.clearTimeout(id));
    };
  }, [replayKey, hydrateFromBackend]);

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
    setActivePage('office');
    setReplayKey((k) => k + 1);
  }, []);

  const handleRestartService = useCallback(
    async (id: ServiceId) => {
      notify(`正在重启 ${id}…`);
      const res = await restartService(id);
      if (res.ok) {
        notify(`${id} 已重启`);
        void hydrateFromBackend(false);
      } else {
        notify(res.error || `${id} 重启失败（请确认控制面已启动）`);
      }
    },
    [notify, hydrateFromBackend],
  );

  const handleEnsureAllServices = useCallback(async () => {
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
    const res = await stopAllServices();
    if (res.ok) {
      notify('已停止托管服务');
      void hydrateFromBackend(false);
    } else {
      notify(res.error || '停止服务失败（请确认控制面在线）');
    }
  }, [notify, hydrateFromBackend]);

  const handleSendMessage = useCallback(
    async (text: string, to: string[], task?: TaskAssignPayload, images?: OfficeImageAttachment[]) => {
      const now = new Date().toTimeString().slice(0, 5);
      const body = task ? task.note || task.title : text;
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
        return;
      }

      if (!backendLive) {
        const nextSeq = (messages[messages.length - 1]?.seq ?? 1240) + 1;
        setMessages((prev) => [
          ...prev,
          {
            seq: nextSeq,
            id: `local-${Date.now()}`,
            source: 'boss',
            sourceName: settings.address || '老大',
            to,
            type: task ? 'task.assign' : 'chat.message',
            text: task ? `[任务 · ${task.title} · ${task.timeoutMinutes}分钟]\n${body}` : body,
            images: images && images.length > 0 ? images : undefined,
            time: now,
            isBoss: true,
          },
        ]);
        notify(`办公室离线，消息仅本地暂存（${res.error || '未连接'}）`);
      } else {
        notify(`发送失败：${res.error || '未知错误'}`);
      }
    },
    [backendLive, hydrateFromBackend, members, messages, notify, settings.address],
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
    async (memberId: OfficeMember['id'], sessionId: string, workspace?: string): Promise<boolean> => {
      const target = members.find((m) => m.id === memberId);
      const res = await setOfficeBinding(memberId, sessionId, workspace);
      notify(
        res.ok
          ? `已为 ${target?.name || memberId} 绑定会话 ${sessionId.slice(0, 12)}`
          : `绑定失败：${res.error || '离线'}`,
      );
      if (res.ok) void hydrateFromBackend(false);
      return res.ok;
    },
    [hydrateFromBackend, members, notify],
  );

  const handleTaskAction = useCallback(
    async (taskId: string, action: 'reassign' | 'over') => {
      if (action === 'over') {
        const res = await closeOfficeTask(taskId);
        if (res.ok) {
          setTasks((prev) => prev.map((t) => (t.id === taskId ? { ...t, status: 'done' as const } : t)));
          notify(`任务 ${taskId} 已收口`);
        } else {
          notify(`收口失败：${res.error || '离线'}`);
        }
      } else {
        const current = tasks.find((t) => t.id === taskId);
        const pool = members.length > 0 ? members : [];
        const curIdx = pool.findIndex((m) => m.name === current?.assignee || m.id === current?.assignee);
        const nextMember = pool.length > 0 ? pool[(curIdx + 1) % pool.length] : null;
        if (!nextMember) {
          notify('当前没有可改派的成员');
          return;
        }
        const res = await reassignOfficeTask(taskId, nextMember.id);
        if (res.ok) {
          notify(`已将任务 ${taskId} 改派给 ${nextMember.name}`);
          void hydrateFromBackend(false);
        } else {
          notify(`改派失败：${res.error || '离线'}`);
        }
      }
    },
    [hydrateFromBackend, notify, tasks],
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
    async (next: AppSettings) => {
      setSettings(next);
      await setInstanceConfig({
        controlPort: next.ports.control,
        officePort: next.ports.office,
        memoryPort: next.ports.memory,
        biliPort: next.ports.bili,
        douyinPort: next.ports.douyin,
        dataRoot: next.dataRoot,
        modelsRoot: next.dataRoot.replace(/data$/i, 'models'),
      });
      await Promise.all([
        saveOfficeAddress(next.address),
        setOfficeDebug(next.debugMode),
        saveClosingReminder(next.closingReminder),
        writeDotWakeConfig(next.dotWake),
      ]);
      lastLogSeqRef.current = 0;
      await hydrateFromBackend(true);
    },
    [hydrateFromBackend],
  );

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
        replayKey={replayKey}
        onboardingMode={onboardingMode}
        onboardingRevealRef={wizardRevealRef}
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
        services={services}
        instanceId={liveInstanceInfo.instanceId}
        dataRoot={liveInstanceInfo.dataRoot}
        onRestartService={handleRestartService}
        onEnsureAllServices={handleEnsureAllServices}
        onStopAllServices={handleStopAllServices}
      />

      {activePage === 'office' && (
        <OfficePage
          entered={workspaceEntered}
          dotWakeEnabled={settings.dotWake.enabled}
          bossName={settings.address || '老大'}
          bossAvatarUrl={memberProfiles.boss?.avatarDataUrl}
          members={members}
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
          onOpenDotWakeSettings={() => {
            setSettingsFocus('dotWake');
            setActivePage('settings');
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
          poolItems={poolItems}
          handoverItems={handoverItems}
          runtimeMetrics={memoryMetrics}
          onUpdateRuntimeMetrics={setMemoryMetrics}
          onNotify={notify}
        />
      )}

      {activePage === 'media' && (
        <MediaPage navCollapsed={navCollapsed} media={media} onUpdateMedia={setMedia} onNotify={notify} />
      )}

      {activePage === 'logs' && (
        <LogsPage
          navCollapsed={navCollapsed}
          logs={logs}
          onClearLogs={() => setLogs([])}
          onAppendLog={(entry) => setLogs((prev) => [...prev, { ...entry, seq: (prev[prev.length - 1]?.seq ?? 100) + 1 }])}
          onNotify={notify}
        />
      )}

      {activePage === 'settings' && (
        <SettingsPage
          navCollapsed={navCollapsed}
          settings={settings}
          liveInstanceId={liveInstanceInfo.instanceId}
          liveDataRoot={liveInstanceInfo.dataRoot}
          focusSection={settingsFocus}
          onClearFocus={() => setSettingsFocus(null)}
          onSaveSettings={handleSaveSettings}
          onThemeChange={handleThemeChange}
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

      {toast && <div className="uc-toast">{toast}</div>}
      <CustomContextMenu onNotify={notify} />
    </div>
  );
}
