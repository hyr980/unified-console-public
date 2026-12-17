import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  Crosshair,
  FolderOpen,
  Palette,
  Play,
  Power,
  RotateCw,
  Spade,
  Unplug,
} from 'lucide-react';
import {
  callGardenMember,
  connectGardenScene,
  controlGardenExtension,
  disconnectGardenScene,
  fetchExtensionDetail,
  fetchGardenEvents,
  fetchGardenMembers,
  fetchGardenStatus,
  fetchGardenVoices,
  fetchSandboxState,
  patchGardenSwitches,
  saveGardenMembers,
  saveGardenVoice,
  sendGardenPlayerSpeech,
  updateSandboxPresence,
  writeGardenAction,
  type ExtensionDetail,
  type GardenStatusResponse,
  type GardenSwitches,
  type GardenVoicesResponse,
  type GodEventItem,
  type SandboxStateResponse,
  type VoiceConfig,
} from '../api/garden';
import type { ExtensionSummary, GitHubStatus, OfficeMember, ServiceStatusItem } from '../api/types';
import { usePresence } from '../hooks/usePresence';
import { GardenCanvas2D, type SpeechBubbleVisual } from '../components/garden/GardenCanvas2D';
import { GardenCardTable } from '../components/garden/GardenCardTable';
import { GardenFeedRail } from '../components/garden/GardenFeedRail';
import {
  GardenBoardModal,
  GardenFirewallModal,
  GardenWorkspaceModal,
} from '../components/garden/GardenModals';
import { GardenRightColumn } from '../components/garden/GardenRightColumn';
import {
  buildWakeEvidenceMap,
  dotWakeTargetIdSet,
  groupMembersByWakeMode,
} from '../components/garden/gardenMemberGroups';
import '../components/garden/gardenStyles.css';

interface VrGardenPageProps {
  navCollapsed: boolean;
  members: OfficeMember[];
  bossName: string;
  resolvedTheme: 'dark' | 'light';
  vrService?: ServiceStatusItem;
  vrExtension?: ExtensionSummary;
  /** 邮件/远程唤醒（dot-wake）目标清单：只用于判定「哪些成员属于远程唤醒分组」，零硬编码 */
  dotWakeTargets?: Array<{ id?: string }>;
  /** 控制面 /overview agents 的 hosts/sessions/officeBinding 证据 + office 在线 id */
  memberWakeEvidence?: {
    agents: Array<{
      id: string;
      hosts?: unknown;
      sessions?: number;
      officeBinding?: { sessionId?: string | null; purpose?: string } | null;
    }>;
    officeOnlineIds: string[];
  };
  /** UC 当前 GitHub 登录态：画布玩家标记优先用其账号头像，未登录/失败回退蓝底「我」 */
  ghStatus?: GitHubStatus | null;
  onRefreshServices: () => Promise<void>;
  onNotify: (msg: string) => void;
}

const WORKSPACE_SEEN_KEY = 'uc.vrGarden.workspaceSeen.v1';
const CARD_SEAT_IDS = ['card-seat-1', 'card-seat-2', 'card-seat-3'];

function makeReqId(prefix: string): string {
  return `${prefix}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
}

export function VrGardenPage({
  navCollapsed,
  members,
  bossName,
  resolvedTheme,
  vrService,
  vrExtension,
  dotWakeTargets,
  memberWakeEvidence,
  ghStatus,
  onRefreshServices,
  onNotify,
}: VrGardenPageProps) {
  const [feedCollapsed, setFeedCollapsed] = useState(false);
  const [rightTopCollapsed, setRightTopCollapsed] = useState(false);
  const [rightVrCollapsed, setRightVrCollapsed] = useState(false);
  const [selectedMemberId, setSelectedMemberId] = useState<string | null>(null);

  const [extDetail, setExtDetail] = useState<ExtensionDetail | null>(null);
  const [status, setStatus] = useState<GardenStatusResponse | null>(null);
  const [sandbox, setSandbox] = useState<SandboxStateResponse | null>(null);
  const [voices, setVoices] = useState<GardenVoicesResponse | null>(null);
  // 成员卡 agentId → Unity 模型名映射（/v1/config/members）；保存后立即刷新并热同步 Unity
  const [modelNames, setModelNames] = useState<Record<string, string>>({});
  const [events, setEvents] = useState<GodEventItem[]>([]);
  const [lastSeenSeq, setLastSeenSeq] = useState(0);
  const [bubbles, setBubbles] = useState<SpeechBubbleVisual[]>([]);

  const [serviceMenuOpen, setServiceMenuOpen] = useState(false);
  const [workspaceOpen, setWorkspaceOpen] = useState<boolean>(() => {
    try {
      return window.localStorage.getItem(WORKSPACE_SEEN_KEY) !== '1';
    } catch {
      return false;
    }
  });
  const [boardOpen, setBoardOpen] = useState(false);
  const [firewallOpen, setFirewallOpen] = useState(false);
  const [cardDockManual, setCardDockManual] = useState<boolean | null>(null);

  const [busyService, setBusyService] = useState(false);
  const [busySwitch, setBusySwitch] = useState(false);
  const [sendingSpeech, setSendingSpeech] = useState(false);
  const [busyCard, setBusyCard] = useState(false);
  const [zoomPct, setZoomPct] = useState(100);
  const [resetViewSignal, setResetViewSignal] = useState(0);

  const lastEventSeqRef = useRef(0);
  const autoConnectTriedRef = useRef(false);
  const serviceMenuRef = useRef<HTMLDivElement | null>(null);
  const liveGenRef = useRef(0);
  // ⚠️ 2026-12-15 评审 L1：1.8s 固定间隔轮询，而单轮内部三个请求超时 3.5/3.5/4s；
  //    后端瞬时变慢时多轮 refreshLive 并发叠加，后发先至会让状态抖动。
  //    计数式在途守卫：非 force（轮询）在上一轮未结束时跳过；force（用户动作后）仍放行。
  const liveInflightRef = useRef(0);

  const serviceRunning = Boolean(vrExtension?.running || vrService?.phase === 'ready');
  const serviceRunningRef = useRef(serviceRunning);
  serviceRunningRef.current = serviceRunning;
  const activePort = extDetail?.port ?? vrExtension?.port ?? vrService?.port ?? 19390;
  const workspacePath = status?.workspacePath || extDetail?.workspacePath || vrExtension?.workspacePath || '';

  const memberNames = useMemo(() => {
    const map: Record<string, string> = {};
    for (const m of members) map[m.id] = m.name;
    return map;
  }, [members]);

  // 按唤醒方式动态分组（零硬编码成员名）：
  //   本机直连成员进主列表；命中 dot-wake 且无任何本机直连证据的进「邮件远程唤醒」折叠组。
  const wakeEvidences = useMemo(
    () =>
      buildWakeEvidenceMap(
        memberWakeEvidence?.agents ?? [],
        memberWakeEvidence?.officeOnlineIds ?? [],
        dotWakeTargetIdSet(dotWakeTargets ?? []),
      ),
    [memberWakeEvidence, dotWakeTargets],
  );
  const { localMembers, remoteWakeMembers } = useMemo(
    () => groupMembersByWakeMode(members, wakeEvidences),
    [members, wakeEvidences],
  );
  const localMemberIds = useMemo(() => new Set(localMembers.map((m) => m.id)), [localMembers]);
  const isRemoteWakeMember = useCallback(
    (id: string) => remoteWakeMembers.some((m) => m.id === id),
    [remoteWakeMembers],
  );

  // 2D 沙盘玩家标记：优先用当前 GitHub 账号头像；未登录 / 加载失败回退蓝底「我」
  const playerAvatarUrl = useMemo(() => {
    if (ghStatus?.loggedIn && ghStatus.login) {
      return `https://github.com/${encodeURIComponent(ghStatus.login)}.png?size=96`;
    }
    return null;
  }, [ghStatus?.loggedIn, ghStatus?.login]);

  // 成员卡模型名初始/轮询读取（GET /v1/config/members，独立于 status，防止老版本 status 缺字段）
  const refreshGardenMembers = useCallback(async () => {
    const res = await fetchGardenMembers();
    if (res.ok && res.data?.ok && res.data.members) {
      setModelNames(res.data.members);
    }
  }, []);

  // Close top service dropdown on outside click
  useEffect(() => {
    if (!serviceMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (serviceMenuRef.current && !serviceMenuRef.current.contains(e.target as Node)) {
        setServiceMenuOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    return () => window.removeEventListener('mousedown', onDown);
  }, [serviceMenuOpen]);

  const refreshExtDetail = useCallback(async () => {
    const res = await fetchExtensionDetail();
    if (res.ok && res.detail) setExtDetail(res.detail);
  }, []);

  const refreshVoices = useCallback(async () => {
    const res = await fetchGardenVoices();
    if (res.ok && res.data?.ok) setVoices(res.data);
  }, []);

  const refreshLive = useCallback(async (force = false) => {
    if (!force && !serviceRunningRef.current) return;
    // ⚠️ 2026-12-15 评审 L1：轮询防重入。非 force 且上一轮仍在途 ⇒ 跳过本轮（不叠加）。
    if (!force && liveInflightRef.current > 0) return;
    liveInflightRef.current += 1;
    try {
      const gen = liveGenRef.current;
      const [stRes, sbRes, evRes] = await Promise.all([
        fetchGardenStatus(),
        fetchSandboxState(),
        fetchGardenEvents(lastEventSeqRef.current, 120),
      ]);
      // 停服/代际切换后的晚归回包一律丢弃，避免停服瞬间把旧沙盘重新写回画面
      if (gen !== liveGenRef.current || (!force && !serviceRunningRef.current)) return;

      if (stRes.ok && stRes.data?.ok) {
        setStatus(stRes.data);
        // 优先用 status 里的 modelNames（老服务没这字段则不动，保留 /v1/config/members 读到的）
        if (stRes.data.modelNames && typeof stRes.data.modelNames === 'object') {
          setModelNames(stRes.data.modelNames);
        }
      }
      if (sbRes.ok && sbRes.data?.ok) {
        setSandbox(sbRes.data);
        // 服务活着但还没有活跃花园实例时，自动创建本机 2D 沙盘实例
        if (!sbRes.data.activeSceneRunId && !autoConnectTriedRef.current) {
          autoConnectTriedRef.current = true;
          const conn = await connectGardenScene({ position: { x: -2.0, y: 0, z: 14.0 }, yaw: 180 });
          if (conn.ok && gen === liveGenRef.current) {
            const sb2 = await fetchSandboxState();
            if (sb2.ok && sb2.data?.ok && gen === liveGenRef.current) setSandbox(sb2.data);
          }
        }
      }
      if (evRes.ok && evRes.data?.ok && Array.isArray(evRes.data.events)) {
        let incoming = evRes.data.events;
        let nextSeq = evRes.data.nextSeq;
        // 后端平滑重启后内存 GodView 的 seq 会从 1 重新起算：若 nextSeq 回退则自动归零重拉
        if (typeof nextSeq === 'number' && nextSeq <= lastEventSeqRef.current && lastEventSeqRef.current > 0) {
          lastEventSeqRef.current = 0;
          setEvents([]);
          setLastSeenSeq(0);
          const reEv = await fetchGardenEvents(0, 120);
          if (gen !== liveGenRef.current) return;
          if (reEv.ok && reEv.data?.ok && Array.isArray(reEv.data.events)) {
            incoming = reEv.data.events;
            nextSeq = reEv.data.nextSeq;
          }
        }
        if (incoming.length > 0) {
          lastEventSeqRef.current = incoming[incoming.length - 1].seq;
          setEvents((prev) => {
            const seen = new Set(prev.map((e) => e.seq));
            const merged = [...prev, ...incoming.filter((e) => !seen.has(e.seq))];
            return merged.slice(-240);
          });
          // Extract new speech bubbles for 2D map (backend pushes speech under kind="routed")
          const now = Date.now();
          const newBubbles: SpeechBubbleVisual[] = [];
          for (const ev of incoming) {
            const k = ev.kind.toLowerCase();
            const d = (ev.data ?? ev.detail ?? {}) as Record<string, unknown>;
            const isRoutedSpeech =
              k === 'routed' && typeof d.speakerId === 'string' && typeof d.text === 'string';
            if (isRoutedSpeech || k.includes('speech') || k.includes('utter') || k.includes('reply')) {
              const speakerId = String(d.speakerId ?? d.characterId ?? 'player');
              const text =
                typeof d.text === 'string' && d.text.trim()
                  ? d.text.trim()
                  : ev.summary.replace(/^[^：:]+[：:]\s*/, '');
              if (text) newBubbles.push({ speakerId, text, atMs: now });
            }
          }
          if (newBubbles.length > 0) {
            setBubbles((prev) => {
              const kept = prev.filter((b) => now - b.atMs < 5500);
              const merged = [...kept];
              for (const nb of newBubbles) {
                // 避免玩家本机发送乐观气泡与后端 routed 事件重复堆叠
                const dup = merged.some(
                  (m) => m.speakerId === nb.speakerId && m.text === nb.text && Math.abs(m.atMs - nb.atMs) < 3500,
                );
                if (!dup) merged.push(nb);
              }
              return merged.slice(-8);
            });
          }
        }
      }
    } finally {
      liveInflightRef.current = Math.max(0, liveInflightRef.current - 1);
    }
  }, []);

  useEffect(() => {
    void refreshExtDetail();
  }, [refreshExtDetail, serviceRunning]);

  useEffect(() => {
    liveGenRef.current += 1;
    if (!serviceRunning) {
      autoConnectTriedRef.current = false;
      lastEventSeqRef.current = 0;
      setSandbox(null);
      setStatus(null);
      setEvents([]);
      setLastSeenSeq(0);
      setBubbles([]);
      setCardDockManual(null);
      setBoardOpen(false);
      return;
    }
    void refreshLive();
    void refreshVoices();
    void refreshGardenMembers();
    const id = window.setInterval(() => void refreshLive(), 1800);
    return () => window.clearInterval(id);
  }, [serviceRunning, refreshLive, refreshVoices, refreshGardenMembers]);

  const playerSeatedSeatId = useMemo(() => {
    const occ = sandbox?.seatOccupants ?? {};
    for (const [seatId, who] of Object.entries(occ)) {
      if (who === 'player') return seatId;
    }
    return null;
  }, [sandbox?.seatOccupants]);

  const playerAtCardTable = Boolean(playerSeatedSeatId && CARD_SEAT_IDS.includes(playerSeatedSeatId));
  const cardDockOpen = cardDockManual !== null ? cardDockManual : playerAtCardTable;

  const serviceMenuPresence = usePresence(serviceMenuOpen, 145);
  const vrBannerPresence = usePresence(serviceRunning && sandbox?.spatialAuthority === 'vr', 165);
  const bottomHudPresence = usePresence(serviceRunning && !cardDockOpen, 165);
  const stoppedCardPresence = usePresence(!serviceRunning, 175);
  const canvasPresence = usePresence(serviceRunning && sandbox?.map ? sandbox.map : null, 180);

  // 玩家刚坐上牌桌时自动展开牌桌，起身时恢复默认
  useEffect(() => {
    if (playerAtCardTable) setCardDockManual(true);
    else if (cardDockManual === true && !playerAtCardTable) setCardDockManual(null);
  }, [playerAtCardTable]);

  async function handleControlExtension(action: 'start' | 'stop' | 'restart') {
    if (busyService) return;
    setBusyService(true);
    setServiceMenuOpen(false);
    const label = action === 'start' ? '启动' : action === 'stop' ? '停止' : '重启';
    onNotify(`正在${label} VR 花园…`);
    try {
      const res = await controlGardenExtension(action);
      if (res.ok) {
        onNotify(`VR 花园已${label}`);
        liveGenRef.current += 1;
        if (action === 'stop' || action === 'restart') {
          lastEventSeqRef.current = 0;
          setEvents([]);
          setLastSeenSeq(0);
          setBubbles([]);
        }
        await onRefreshServices();
        await refreshExtDetail();
        if (action !== 'stop') {
          autoConnectTriedRef.current = false;
          await refreshLive(true);
          await refreshVoices();
          await refreshGardenMembers();
        }
      } else {
        onNotify(`${label}失败：${res.error || '未知错误'}`);
      }
    } finally {
      setBusyService(false);
    }
  }

  async function handlePatchSwitches(patch: Partial<GardenSwitches>, restartAfter = false) {
    if (busySwitch) return;
    setBusySwitch(true);
    try {
      const res = await patchGardenSwitches(patch);
      if (!res.ok) {
        onNotify(`更新开关失败：${res.error || '未知错误'}`);
        return;
      }
      if (res.data?.switches) {
        setStatus((prev) => (prev ? { ...prev, switches: res.data!.switches } : prev));
      }
      if (restartAfter) {
        onNotify('正在平滑重启以生效监听地址…');
        const rr = await controlGardenExtension('restart');
        if (rr.ok) {
          onNotify('局域网监听已更新');
          liveGenRef.current += 1;
          lastEventSeqRef.current = 0;
          setEvents([]);
          setLastSeenSeq(0);
          autoConnectTriedRef.current = false;
          await onRefreshServices();
          await refreshExtDetail();
        } else {
          onNotify(`重启失败：${rr.error || '未知错误'}`);
        }
      }
      await refreshLive(true);
    } finally {
      setBusySwitch(false);
    }
  }

  async function handleCallMember(memberId: string) {
    // 邮件/远程唤醒成员没有本机直连花园会话，不允许误呼叫入园（避免把远程模型错配成本机角色）
    if (!localMemberIds.has(memberId)) {
      onNotify(isRemoteWakeMember(memberId) ? '邮件远程唤醒成员不支持呼叫进场' : '成员信息尚未就绪，请稍后再试');
      return;
    }
    const res = await callGardenMember(memberId, sandbox?.activeSceneRunId ?? undefined);
    if (res.ok && res.data) {
      onNotify(res.data.woken ? `已呼叫 ${memberNames[memberId] || memberId}` : res.data.detail);
      await refreshLive();
    } else {
      onNotify(`呼叫失败：${res.error || '请确认花园服务已启动'}`);
    }
  }

  async function handleSpawnMember(memberId: string) {
    if (!localMemberIds.has(memberId)) {
      onNotify(isRemoteWakeMember(memberId) ? '邮件远程唤醒成员不能直接放入沙盘' : '成员信息尚未就绪，请稍后再试');
      return;
    }
    const idx = Math.max(0, localMembers.findIndex((m) => m.id === memberId));
    // 2026-12-16：默认落点对齐 Unity「南广场黑门前方形石板区品字形 3 点」（左中 / 中偏下 / 右中），
    // 朝向 yaw=180 面向花园内部；与 console-garden 沙盘 enter 的默认安全点、Unity defaultSpawnPoints 同源。
    // 第 4 位起回退旧的半径散开兜底。
    const spawnPts: Array<[number, number, number]> = [
      [-3.4, 15.6, 180],
      [-2.0, 14.3, 180],
      [-0.6, 15.6, 180],
    ];
    const fallbackPts: Array<[number, number, number]> = [
      [-1.5, 9.5, 0],
      [1.8, 9.5, 0],
      [0.0, 6.2, 0],
      [-4.2, 7.5, 0],
    ];
    const slot = idx < spawnPts.length ? spawnPts[idx] : fallbackPts[(idx - spawnPts.length) % fallbackPts.length];
    const pos: [number, number] = [slot[0], slot[1]];
    const res = await updateSandboxPresence({
      characterId: memberId,
      present: true,
      position: pos,
      yaw: slot[2],
      sceneRunId: sandbox?.activeSceneRunId ?? undefined,
    });
    if (res.ok) {
      onNotify(`已将 ${memberNames[memberId] || memberId} 放入沙盘`);
      await refreshLive();
    } else {
      onNotify(`放置失败：${res.error || '未知错误'}`);
    }
  }

  async function handleRemoveMember(memberId: string) {
    if (!localMemberIds.has(memberId)) {
      onNotify(isRemoteWakeMember(memberId) ? '邮件远程唤醒成员不在实时花园中' : '成员信息尚未就绪，请稍后再试');
      return;
    }
    const res = await updateSandboxPresence({
      characterId: memberId,
      present: false,
      sceneRunId: sandbox?.activeSceneRunId ?? undefined,
    });
    if (res.ok) {
      onNotify(`已请出 ${memberNames[memberId] || memberId}`);
      await refreshLive();
    } else {
      onNotify(`请出失败：${res.error || '未知错误'}`);
    }
  }

  /**
   * 保存成员卡 ↔ Unity 模型名（POST /v1/config/members）。
   * 空串=解除绑定。只对「本机直连」成员开放（远程唤醒成员没有本机 Unity 模型可绑）。
   * 保存后立刻刷新 status/sandbox（后端同时清理旧兜底别名），并重新拉映射确认落盘结果。
   */
  async function handleSaveModelName(memberId: string, unityModel: string) {
    if (!localMemberIds.has(memberId)) {
      onNotify('邮件远程唤醒成员不参与本机 Unity 模型绑定');
      return;
    }
    const cleaned = unityModel.trim();
    const res = await saveGardenMembers({ patch: { [memberId]: cleaned } });
    if (res.ok && res.data?.ok) {
      setModelNames(res.data.members ?? {});
      onNotify(
        cleaned
          ? `已保存 ${memberNames[memberId] || memberId} → ${cleaned}`
          : `已解除 ${memberNames[memberId] || memberId} 的 Unity 模型绑定`,
      );
      // 后端保存时已清理旧兜底别名，立刻刷新状态让沙盘/详情同步到最新
      await refreshLive(true);
      await refreshGardenMembers();
    } else {
      onNotify(`保存 Unity 模型名失败：${res.error || res.data?.error || '未知错误'}`);
      // 失败时回读真实映射，让编辑框草稿恢复服务端事实（如清空解绑失败不能显示成已空）
      await refreshGardenMembers();
    }
  }

  async function handleMovePlayer(x: number, z: number) {
    if (!serviceRunning || !sandbox?.activeSceneRunId) return;
    const res = await writeGardenAction({
      characterId: 'player',
      requestId: makeReqId('pmove'),
      moveTo: { x, y: 0, z },
    });
    if (res.ok) {
      setSandbox((prev) =>
        prev?.snapshot
          ? {
              ...prev,
              snapshot: {
                ...prev.snapshot,
                player: { ...prev.snapshot.player, position: { x, y: 0, z } },
              },
            }
          : prev,
      );
    }
  }

  async function handleDragCharacter(characterId: string, x: number, z: number) {
    if (!serviceRunning) return;
    // 邮件远程唤醒成员不在实时花园主列表里，不允许透过沙盘拖拽把它塞进角色表
    if (!localMemberIds.has(characterId)) return;
    const res = await updateSandboxPresence({
      characterId,
      present: true,
      position: [x, z],
      sceneRunId: sandbox?.activeSceneRunId ?? undefined,
    });
    if (res.ok) {
      await refreshLive();
    } else {
      onNotify(`移动角色失败：${res.error || '当前可能由 VR 端接管'}`);
    }
  }

  async function handleClickSeat(seatId: string) {
    if (!serviceRunning || !sandbox?.activeSceneRunId) return;
    const occupant = sandbox.seatOccupants[seatId];
    if (occupant === 'player') {
      const res = await writeGardenAction({
        characterId: 'player',
        requestId: makeReqId('stand'),
        interaction: { op: 'stand' },
      });
      if (res.ok) await refreshLive();
      else onNotify(`起身失败：${res.error || '未知错误'}`);
      return;
    }
    if (occupant && occupant !== 'player') {
      onNotify(`该座位已被 ${memberNames[occupant] || occupant} 占用`);
      return;
    }
    const res = await writeGardenAction({
      characterId: 'player',
      requestId: makeReqId('sit'),
      interaction: { op: 'sit', seatId },
    });
    if (res.ok) {
      await refreshLive();
    } else {
      onNotify(`落座失败：${res.error || '未知错误'}`);
    }
  }

  async function handleSitCardSeat() {
    const occ = sandbox?.seatOccupants ?? {};
    const free = CARD_SEAT_IDS.find((id) => !occ[id]);
    if (!free) {
      onNotify('牌桌三把椅子已坐满');
      return;
    }
    await handleClickSeat(free);
  }

  async function handleStand() {
    if (!serviceRunning) return;
    setBusyCard(true);
    try {
      const res = await writeGardenAction({
        characterId: 'player',
        requestId: makeReqId('stand'),
        interaction: { op: 'stand' },
      });
      if (res.ok) await refreshLive();
      else onNotify(`起身失败：${res.error || '未知错误'}`);
    } finally {
      setBusyCard(false);
    }
  }

  async function handleCardAction(
    action:
      | { op: 'bid' }
      | { op: 'rob' }
      | { op: 'pass_bid' }
      | { op: 'play'; cards: string[] }
      | { op: 'pass' },
  ): Promise<boolean> {
    if (busyCard) return false;
    setBusyCard(true);
    try {
      const res = await writeGardenAction({
        characterId: 'player',
        requestId: makeReqId('card'),
        cardAction: action,
      });
      if (res.ok) {
        await refreshLive();
        return true;
      } else {
        onNotify(`出牌失败：${res.error || '不符合规则'}`);
        return false;
      }
    } finally {
      setBusyCard(false);
    }
  }

  async function handleSendSpeech(text: string) {
    if (!serviceRunning) {
      onNotify('VR 花园服务未启动');
      return;
    }
    setSendingSpeech(true);
    try {
      const p = sandbox?.snapshot?.player?.position;
      const res = await sendGardenPlayerSpeech({
        text,
        position: p ? [p.x, p.z] : undefined,
        sceneRunId: sandbox?.activeSceneRunId ?? undefined,
      });
      if (res.ok) {
        setBubbles((prev) => [...prev, { speakerId: 'player', text, atMs: Date.now() }].slice(-8));
        await refreshLive();
      } else {
        onNotify(`发送失败：${res.error || '未知错误'}`);
      }
    } finally {
      setSendingSpeech(false);
    }
  }

  async function handleSaveVoice(characterId: string, config: VoiceConfig) {
    const res = await saveGardenVoice(characterId, config);
    if (res.ok) {
      onNotify(`已保存 ${memberNames[characterId] || characterId} 的音色`);
      await refreshVoices();
    } else {
      onNotify(`保存音色失败：${res.error || '未知错误'}`);
    }
  }

  async function handleSaveBoard(svg: string, summary?: string) {
    const res = await writeGardenAction({
      characterId: 'player',
      requestId: makeReqId('board'),
      board: { svg, summary },
    });
    if (res.ok) {
      onNotify('画板已更新');
      await refreshLive();
    } else {
      onNotify(`更新画板失败：${res.error || '未知错误'}`);
    }
  }

  async function handleDisconnectVr() {
    const res = await disconnectGardenScene(sandbox?.activeSceneRunId ?? undefined);
    if (res.ok) {
      onNotify('已断开 VR 端，切回 2D 沙盘');
      await refreshLive();
    } else {
      onNotify(`断开失败：${res.error || '未知错误'}`);
    }
  }

  const playerTransform = sandbox?.snapshot?.player ?? { position: { x: -2.0, y: 0, z: 14.0 }, yaw: 180 };

  return (
    <div className="vg-root">
      {/* 全屏透明 2D 真实 Unity 花园沙盘（停服时淡出卸载，不可交互） */}
      {canvasPresence.present && (
        <GardenCanvas2D
          closing={canvasPresence.closing}
          interactive={serviceRunning}
          map={canvasPresence.value}
          player={playerTransform}
          characters={sandbox?.snapshot?.characters ?? []}
          presence={sandbox?.presence ?? []}
          seatOccupants={sandbox?.seatOccupants ?? {}}
          members={localMembers}
          playerAvatarUrl={playerAvatarUrl}
          selectedMemberId={selectedMemberId}
          hearingRouting={Boolean(status?.switches?.hearingRouting || status?.switches?.vrMode)}
          spatialAuthority={sandbox?.spatialAuthority ?? null}
          resolvedTheme={resolvedTheme}
          bubbles={bubbles}
          resetViewSignal={resetViewSignal}
          onSelectMember={setSelectedMemberId}
          onMovePlayer={(x, z) => void handleMovePlayer(x, z)}
          onDragCharacter={(id, x, z) => void handleDragCharacter(id, x, z)}
          onClickSeat={(seatId) => void handleClickSeat(seatId)}
          onClickBoard={() => setBoardOpen(true)}
          onZoomChange={setZoomPct}
        />
      )}

      {/* 未启动时的极简居中启动卡（带淡入淡出与弹入退场） */}
      {stoppedCardPresence.present && (
        <div
          style={{
            position: 'fixed',
            inset: 0,
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'none',
            zIndex: 'var(--z-island)',
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            data-closing={stoppedCardPresence.closing || undefined}
            style={{
              pointerEvents: 'auto',
              padding: '18px 22px',
              display: 'flex',
              alignItems: 'center',
              gap: 14,
            }}
          >
            <span className="status-dot" />
            <span style={{ fontSize: 13.5, fontWeight: 500 }}>VR 花园服务未启动</span>
            <button
              type="button"
              className="primary-btn"
              disabled={busyService}
              onClick={() => void handleControlExtension('start')}
            >
              <Play size={13} />
              <span>{busyService ? '启动中…' : '启动'}</span>
            </button>
          </div>
        </div>
      )}

      {/* 顶部极简胶囊（页面进场带 .enter-top-center） */}
      <div className="glass-island enter-top-center vg-top-pill" ref={serviceMenuRef}>
        <button
          type="button"
          className="toggle-switch"
          role="switch"
          aria-label={serviceRunning ? '关闭 VR 花园服务' : '启动 VR 花园服务'}
          title={serviceRunning ? '关闭 VR 花园服务' : '启动 VR 花园服务'}
          aria-checked={serviceRunning}
          data-checked={serviceRunning ? 'true' : 'false'}
          disabled={busyService}
          style={{ marginLeft: 3 }}
          onClick={() => void handleControlExtension(serviceRunning ? 'stop' : 'start')}
        />

        <div style={{ position: 'relative' }}>
          <button
            type="button"
            className={`vg-top-chip ${serviceMenuOpen ? 'active' : ''}`}
            aria-expanded={serviceMenuOpen}
            onClick={() => setServiceMenuOpen((v) => !v)}
          >
            <span className={serviceRunning ? 'status-dot online' : 'status-dot'} />
            <span className="mono">{serviceRunning ? activePort : '已关闭'}</span>
            <ChevronDown size={13} className="vg-chevron" data-open={serviceMenuOpen || undefined} />
          </button>

          {serviceMenuPresence.present && (
            <div
              className="glass-island-strong vg-drop-menu"
              data-closing={serviceMenuPresence.closing || undefined}
              style={{
                position: 'absolute',
                top: 'calc(100% + 8px)',
                left: 0,
                width: 168,
                padding: 6,
                display: 'flex',
                flexDirection: 'column',
                gap: 3,
                zIndex: 'var(--z-popover)',
              }}
            >
              {serviceRunning ? (
                <>
                  <button
                    type="button"
                    className="nav-item-btn"
                    style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '7px 10px', borderRadius: 'var(--radius-sm)', fontSize: 12.5 }}
                    disabled={busyService}
                    onClick={() => void handleControlExtension('restart')}
                  >
                    <RotateCw size={13} />
                    <span>平滑重启</span>
                  </button>
                  <button
                    type="button"
                    className="nav-item-btn"
                    style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '7px 10px', borderRadius: 'var(--radius-sm)', fontSize: 12.5 }}
                    disabled={busyService}
                    onClick={() => void handleControlExtension('stop')}
                  >
                    <Power size={13} />
                    <span>停止服务</span>
                  </button>
                </>
              ) : (
                <button
                  type="button"
                  className="nav-item-btn"
                  style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '7px 10px', borderRadius: 'var(--radius-sm)', fontSize: 12.5 }}
                  disabled={busyService}
                  onClick={() => void handleControlExtension('start')}
                >
                  <Play size={13} />
                  <span>启动服务</span>
                </button>
              )}
              <div className="hairline" style={{ margin: '2px 0' }} />
              <button
                type="button"
                className="nav-item-btn"
                style={{ display: 'flex', alignItems: 'center', gap: 8, padding: '7px 10px', borderRadius: 'var(--radius-sm)', fontSize: 12.5 }}
                onClick={() => {
                  setServiceMenuOpen(false);
                  setWorkspaceOpen(true);
                }}
              >
                <FolderOpen size={13} />
                <span>花园工作区</span>
              </button>
            </div>
          )}
        </div>

        <div className="vg-top-divider" />

        <button
          type="button"
          className={`vg-top-chip ${boardOpen ? 'active' : ''}`}
          disabled={!serviceRunning}
          onClick={() => setBoardOpen(true)}
        >
          <Palette size={13.5} />
          <span>画板</span>
        </button>

        <button
          type="button"
          className={`vg-top-chip ${cardDockOpen ? 'active' : ''}`}
          disabled={!serviceRunning}
          onClick={() => setCardDockManual((prev) => !(prev !== null ? prev : playerAtCardTable))}
        >
          <Spade size={13.5} />
          <span>牌桌</span>
        </button>

        <div className="vg-top-divider" />

        <span
          className="vg-top-chip"
          style={{ cursor: 'default', paddingRight: 10 }}
          title={status?.switches?.lanEnabled ? `局域网已开放 · ${extDetail?.lanAddress || ''}` : '仅本机回环'}
        >
          <span className={status?.switches?.lanEnabled ? 'status-dot online' : 'status-dot'} />
          <span>LAN</span>
        </span>
      </div>

      {/* VR 接管只读横幅（带平滑滑入退场） */}
      {vrBannerPresence.present && (
        <div
          className="glass-island-strong vg-vr-banner vg-banner-anim"
          data-closing={vrBannerPresence.closing || undefined}
        >
          <span className="status-dot warn dot-pulse" />
          <span>VR 端已接管</span>
          <button
            type="button"
            className="ghost-btn"
            style={{ padding: '3px 9px', fontSize: 11.5 }}
            onClick={() => void handleDisconnectVr()}
          >
            <Unplug size={12} />
            <span>断开</span>
          </button>
        </div>
      )}

      {/* 左侧事件/聊天双模式栏（紧邻 LeftNavIsland） */}
      <GardenFeedRail
        navCollapsed={navCollapsed}
        collapsed={feedCollapsed}
        onToggleCollapse={() => setFeedCollapsed((v) => !v)}
        events={events}
        lastSeenSeq={lastSeenSeq}
        onMarkSeen={setLastSeenSeq}
        bossName={bossName}
        memberNames={memberNames}
        serviceRunning={serviceRunning}
        sending={sendingSpeech}
        onSendSpeech={handleSendSpeech}
      />

      {/* 右侧双独立折叠列（右上成员/常规 + 右下独立 VR 模式卡） */}
      <GardenRightColumn
        topCollapsed={rightTopCollapsed}
        onToggleTopCollapse={() => setRightTopCollapsed((v) => !v)}
        vrCollapsed={rightVrCollapsed}
        onToggleVrCollapse={() => setRightVrCollapsed((v) => !v)}
        members={members}
        localMembers={localMembers}
        remoteWakeMembers={remoteWakeMembers}
        modelNames={modelNames}
        selectedMemberId={selectedMemberId}
        onSelectMember={setSelectedMemberId}
        onSaveModelName={handleSaveModelName}
        presence={sandbox?.presence ?? []}
        characters={sandbox?.snapshot?.characters ?? []}
        seatOccupants={sandbox?.seatOccupants ?? {}}
        gardenBindings={sandbox?.gardenBindings ?? []}
        switches={status?.switches ?? null}
        models={status?.models ?? []}
        presentAiCount={status?.presentAiCount}
        activeSlots={status?.activeSlots}
        slotReason={status?.slotReason}
        voices={voices}
        extDetail={extDetail}
        serviceRunning={serviceRunning}
        busySwitch={busySwitch}
        onPatchSwitches={handlePatchSwitches}
        onCallMember={handleCallMember}
        onRemoveMember={handleRemoveMember}
        onSpawnMember={handleSpawnMember}
        onSaveVoice={handleSaveVoice}
        onOpenFirewallModal={() => setFirewallOpen(true)}
        onOpenWorkspaceModal={() => setWorkspaceOpen(true)}
        onNotify={onNotify}
      />

      {/* 底部上下文区域：牌桌与坐标胶囊各自独立进退场动效 */}
      <GardenCardTable
        open={serviceRunning && cardDockOpen}
        cards={sandbox?.cards ?? null}
        seated={playerAtCardTable}
        bossName={bossName}
        memberNames={memberNames}
        busy={busyCard}
        onCardAction={handleCardAction}
        onSitCardSeat={handleSitCardSeat}
        onStand={handleStand}
        onClose={() => setCardDockManual(false)}
      />

      {bottomHudPresence.present && (
        <div
          className="glass-island vg-bottom-hud vg-dock-anim"
          data-closing={bottomHudPresence.closing || undefined}
        >
          <span className="mono">
            {playerTransform.position.x.toFixed(1)}, {playerTransform.position.z.toFixed(1)}
          </span>
          <span style={{ opacity: 0.35 }}>|</span>
          <span className="mono">{zoomPct}%</span>
          <button
            type="button"
            className="icon-btn"
            style={{ width: 22, height: 22 }}
            title="重置视图"
            onClick={() => setResetViewSignal((n) => n + 1)}
          >
            <Crosshair size={12.5} />
          </button>
        </div>
      )}

      {/* 弹窗组 */}
      <GardenWorkspaceModal
        open={workspaceOpen}
        workspacePath={workspacePath}
        members={members}
        gardenBindings={sandbox?.gardenBindings ?? []}
        onClose={() => {
          setWorkspaceOpen(false);
          try {
            window.localStorage.setItem(WORKSPACE_SEEN_KEY, '1');
          } catch {
            // ignore
          }
        }}
        onNotify={onNotify}
      />

      <GardenBoardModal
        open={boardOpen}
        summary={sandbox?.board?.summary ?? ''}
        svg={sandbox?.board?.svg ?? ''}
        image={sandbox?.board?.image ?? null}
        onSaveBoard={handleSaveBoard}
        onClose={() => setBoardOpen(false)}
      />

      <GardenFirewallModal
        open={firewallOpen}
        firewall={extDetail?.firewall}
        onClose={() => setFirewallOpen(false)}
        onNotify={onNotify}
      />
    </div>
  );
}
