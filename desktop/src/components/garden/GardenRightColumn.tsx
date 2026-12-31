import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  ChevronRight,
  Copy,
  PanelRightClose,
  PanelRightOpen,
  Radio,
  ShieldAlert,
  ShieldCheck,
  Sliders,
  Users,
  Volume2,
} from 'lucide-react';
import type {
  ExtensionDetail,
  GardenBindingInfo,
  GardenCharacterSnapshot,
  GardenModelStatus,
  GardenPresenceEntry,
  GardenSwitches,
  GardenVoicesResponse,
  VoiceConfig,
} from '../../api/garden';
import type { OfficeMember } from '../../api/types';
import { usePresence } from '../../hooks/usePresence';
import { SidebarMemberList } from '../SidebarMemberList';
import { UcGlassSelect } from '../UcGlassSelect';
import { copyText } from '../../utils/clipboard';

interface GardenRightColumnProps {
  topCollapsed: boolean;
  onToggleTopCollapse: () => void;
  vrCollapsed: boolean;
  onToggleVrCollapse: () => void;
  members: OfficeMember[];
  /** 本机直连成员：主列表 + 可呼叫/入场/编辑 Unity 模型名 */
  localMembers: OfficeMember[];
  /** 邮件/远程唤醒成员：折叠次级分组，只读展示，不开放呼叫/放入 */
  remoteWakeMembers: OfficeMember[];
  /** 当前 agentId → Unity 模型名映射（来自 /v1/config/members） */
  modelNames: Record<string, string>;
  selectedMemberId: string | null;
  onSelectMember: (id: string | null) => void;
  /** 保存某成员的 Unity 模型名；空串=解除绑定。成功后由父层刷新状态。 */
  onSaveModelName: (memberId: string, unityModel: string) => Promise<void>;
  presence: GardenPresenceEntry[];
  characters: GardenCharacterSnapshot[];
  seatOccupants: Record<string, string>;
  gardenBindings: GardenBindingInfo[];
  switches: GardenSwitches | null;
  models: GardenModelStatus[];
  /** 2026-12-17：并发槽位实时状态（来自 /v1/status） */
  presentAiCount?: number;
  activeSlots?: number;
  slotReason?: string;
  voices: GardenVoicesResponse | null;
  extDetail: ExtensionDetail | null;
  serviceRunning: boolean;
  busySwitch: boolean;
  onPatchSwitches: (patch: Partial<GardenSwitches>, restartAfter?: boolean) => Promise<void>;
  onCallMember: (memberId: string) => Promise<void>;
  onRemoveMember: (memberId: string) => Promise<void>;
  onSpawnMember: (memberId: string) => Promise<void>;
  onSaveVoice: (characterId: string, config: VoiceConfig) => Promise<void>;
  onOpenFirewallModal: () => void;
  onOpenWorkspaceModal: () => void;
  onNotify: (msg: string) => void;
}

export function GardenRightColumn({
  topCollapsed,
  onToggleTopCollapse,
  vrCollapsed,
  onToggleVrCollapse,
  members,
  localMembers,
  remoteWakeMembers,
  modelNames,
  selectedMemberId,
  onSelectMember,
  onSaveModelName,
  presence,
  characters,
  seatOccupants,
  gardenBindings,
  switches,
  models,
  presentAiCount,
  activeSlots,
  slotReason,
  voices,
  extDetail,
  serviceRunning,
  busySwitch,
  onPatchSwitches,
  onCallMember,
  onRemoveMember,
  onSpawnMember,
  onSaveVoice,
  onOpenFirewallModal,
  onOpenWorkspaceModal,
  onNotify,
}: GardenRightColumnProps) {
  const [tab, setTab] = useState<'members' | 'general'>('members');
  const [voiceOpen, setVoiceOpen] = useState(false);
  const [voiceDraft, setVoiceDraft] = useState<VoiceConfig>({
    mode: 'builtin',
    voiceId: '',
    speed: 1,
    volume: 1,
  });
  const [savingVoice, setSavingVoice] = useState(false);
  const [copiedLan, setCopiedLan] = useState(false);
  // 邮件远程唤醒折叠组（默认收起，不混入实时入场主列表）
  const [remoteGroupOpen, setRemoteGroupOpen] = useState(false);
  // Unity 模型名编辑草稿：selectedMemberId 变化或映射刷新时同步
  const [modelDraft, setModelDraft] = useState('');
  const [savingModel, setSavingModel] = useState(false);

  // 两张卡片各自独立进退场动效
  const topCardPresence = usePresence(!topCollapsed, 175);
  const topPillPresence = usePresence(topCollapsed, 155);
  const vrCardPresence = usePresence(!vrCollapsed, 175);
  const vrPillPresence = usePresence(vrCollapsed, 155);

  const presenceMap = useMemo(() => {
    const map = new Map<string, 'present' | 'calling' | 'absent'>();
    for (const p of presence) map.set(p.characterId, p.state);
    return map;
  }, [presence]);

  const boundSet = useMemo(() => new Set(gardenBindings.map((b) => b.agentId)), [gardenBindings]);

  const selectedMember = useMemo(
    () => members.find((m) => m.id === selectedMemberId) ?? null,
    [members, selectedMemberId],
  );
  // 缓存最近选中的成员，确保手风琴收起动画期间内容不会提前蒸发
  const lastMemberRef = useRef<OfficeMember | null>(null);
  if (selectedMember) lastMemberRef.current = selectedMember;
  const drawerMember = selectedMember ?? lastMemberRef.current;

  const activeDetailId = drawerMember?.id ?? null;
  const drawerIsRemote = Boolean(
    drawerMember && remoteWakeMembers.some((m) => m.id === drawerMember.id),
  );
  const drawerUnityModel = activeDetailId ? modelNames[activeDetailId] ?? '' : '';
  const lastModelSyncRef = useRef<{ memberId: string | null; value: string }>({ memberId: null, value: '' });
  // 切换选中成员时直接同步；同一成员下仅在本地草稿未被改动时跟随轮询刷新
  useEffect(() => {
    const prev = lastModelSyncRef.current;
    if (prev.memberId !== activeDetailId || modelDraft === prev.value) {
      setModelDraft(drawerUnityModel);
      lastModelSyncRef.current = { memberId: activeDetailId, value: drawerUnityModel };
    }
  }, [activeDetailId, drawerUnityModel, modelDraft]);

  // 保存前清掉首尾空白，与后端 sanitize 口径一致；空串=解除该成员绑定
  const submitModelName = () => {
    if (savingModel || !drawerMember) return;
    const cleaned = modelDraft.trim();
    setSavingModel(true);
    void onSaveModelName(drawerMember.id, cleaned).finally(() => setSavingModel(false));
  };

  const selectedCharSnap = useMemo(
    () => characters.find((c) => c.characterId === activeDetailId) ?? null,
    [characters, activeDetailId],
  );

  const selectedSeat = useMemo(() => {
    if (!activeDetailId) return null;
    for (const [seatId, who] of Object.entries(seatOccupants)) {
      if (who === activeDetailId) return seatId;
    }
    return selectedCharSnap?.seatId ?? null;
  }, [seatOccupants, activeDetailId, selectedCharSnap]);

  useEffect(() => {
    if (!selectedMemberId) return;
  }, [selectedMemberId, voices]);
  const lastVoiceSyncRef = useRef<{ memberId: string | null; sig: string }>({ memberId: null, sig: '' });
  useEffect(() => {
    if (!selectedMemberId) return;
    const existing = voices?.configs?.[selectedMemberId];
    const nextDraft = existing
      ? {
          mode: (existing.mode === 'custom' ? 'custom' : 'builtin') as 'custom' | 'builtin',
          voiceId: existing.voiceId ?? '',
          speed: typeof existing.speed === 'number' ? existing.speed : 1,
          volume: typeof existing.volume === 'number' ? existing.volume : 1,
        }
      : {
          mode: 'builtin' as const,
          voiceId: voices?.voices?.find((v) => v.mode === 'builtin')?.voiceId ?? '',
          speed: 1,
          volume: 1,
        };
    const nextSig = JSON.stringify(nextDraft);
    const curSig = JSON.stringify(voiceDraft);
    const prev = lastVoiceSyncRef.current;
    if (prev.memberId !== selectedMemberId || curSig === prev.sig) {
      setVoiceDraft(nextDraft);
      lastVoiceSyncRef.current = { memberId: selectedMemberId, sig: nextSig };
    }
  }, [selectedMemberId, voices, voiceDraft]);
  // M6-P3-1: legacy block skipped
  const _legacyExisting = null as { mode?: string; voiceId?: string; speed?: number; volume?: number } | null;
  if (_legacyExisting) {
    const existing = _legacyExisting;
    if (existing) {
      setVoiceDraft({
        mode: existing.mode === 'custom' ? 'custom' : 'builtin',
        voiceId: existing.voiceId ?? '',
        speed: typeof existing.speed === 'number' ? existing.speed : 1,
        volume: typeof existing.volume === 'number' ? existing.volume : 1,
      });
    } else {
      const firstBuiltin = voices?.voices?.find((v) => v.mode === 'builtin')?.voiceId ?? '';
      setVoiceDraft({ mode: 'builtin', voiceId: firstBuiltin, speed: 1, volume: 1 });
    }
  }

  const resolvedVoice = useMemo(
    () => voices?.resolved?.find((r) => r.characterId === activeDetailId) ?? null,
    [voices, activeDetailId],
  );

  const filteredVoices = useMemo(
    () => (voices?.voices ?? []).filter((v) => v.mode === voiceDraft.mode),
    [voices, voiceDraft.mode],
  );

  const modelConfigured = useMemo(() => {
    const map = new Map<string, boolean>();
    for (const m of models) map.set(m.role, m.configured);
    return map;
  }, [models]);

  const vrMode = switches?.vrMode ?? false;
  const hearingLocked = vrMode;
  const lanAddress = extDetail?.lanAddress || `127.0.0.1:${extDetail?.port ?? 19390}`;

  return (
    <div className="vg-right-col">
      {/* 右上槽位：独立收起/展开弹簧滑入与退场 */}
      <div className="vg-right-top-slot enter-right">
        {topCardPresence.present && (
          <section
            className="glass-island edge-right vg-right-top-card vg-slide-right"
            data-closing={topCardPresence.closing || undefined}
            aria-label="成员与常规设置"
          >
            <div className="vg-panel-head">
              <span key={tab} className="enter-swap" style={{ fontSize: 13.5, fontWeight: 600 }}>
                {tab === 'members' ? '成员' : '常规与网络'}
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <button
                  type="button"
                  className={`icon-btn ${tab === 'members' ? 'active' : ''}`}
                  title="成员"
                  onClick={() => setTab('members')}
                >
                  <Users size={15} />
                </button>
                <button
                  type="button"
                  className={`icon-btn ${tab === 'general' ? 'active' : ''}`}
                  title="常规与网络"
                  onClick={() => setTab('general')}
                >
                  <Sliders size={15} />
                </button>
                <button
                  type="button"
                  className="icon-btn"
                  title="收起面板"
                  onClick={onToggleTopCollapse}
                >
                  <PanelRightClose size={15} />
                </button>
              </div>
            </div>

            <div className="hairline" />

            <div key={tab} className="vg-panel-body enter-swap">
              {tab === 'members' ? (
                <>
                  <SidebarMemberList
                    members={localMembers}
                    selectedId={selectedMemberId}
                    onSelect={(id) => {
                      onSelectMember(id);
                      if (!id) setVoiceOpen(false);
                    }}
                    renderTrailing={(member) => {
                      const st = presenceMap.get(member.id) ?? 'absent';
                      const cls =
                        st === 'present'
                          ? 'status-dot online'
                          : st === 'calling'
                            ? 'status-dot warn dot-pulse'
                            : 'status-dot';
                      const title =
                        st === 'present' ? '在场' : st === 'calling' ? '呼叫中' : '未进场';
                      return <span className={cls} role="img" aria-label={title} title={title} />;
                    }}
                  />

                  {localMembers.length === 0 && remoteWakeMembers.length > 0 && (
                    <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '10px 4px' }}>
                      暂无本机直连成员
                    </div>
                  )}

                  {members.length === 0 && (
                    <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '12px 4px' }}>
                      暂无已登记成员
                    </div>
                  )}

                  {/* 邮件/远程唤醒成员：折叠次级分组，只读查看，不混入实时入场主列表 */}
                  {remoteWakeMembers.length > 0 && (
                    <div className="vg-remote-group">
                      <button
                        type="button"
                        className="vg-remote-group-head"
                        aria-expanded={remoteGroupOpen}
                        onClick={() => setRemoteGroupOpen((v) => !v)}
                      >
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                          <ChevronRight
                            size={13}
                            className="vg-chevron-right"
                            data-open={remoteGroupOpen || undefined}
                          />
                          <span>邮件远程唤醒</span>
                          <span className="vg-remote-badge">{remoteWakeMembers.length}</span>
                        </span>
                        <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>仅邮件唤醒</span>
                      </button>
                      <div className="accordion-grid" data-open={remoteGroupOpen}>
                        <div className="accordion-inner">
                          <div className="vg-remote-note">
                            由邮件唤醒，没有本机直连会话，不支持实时呼叫/入场。
                          </div>
                          <SidebarMemberList
                            members={remoteWakeMembers}
                            selectedId={selectedMemberId}
                            onSelect={(id) => {
                              onSelectMember(id);
                              if (!id) setVoiceOpen(false);
                            }}
                            renderTrailing={() => (
                              <span className="vg-remote-tag" title="邮件远程唤醒">
                                邮件
                              </span>
                            )}
                          />
                        </div>
                      </div>
                    </div>
                  )}

                  {/* 成员详情手风琴抽屉（与 OfficePage 一致的 .accordion-grid） */}
                  <div className="accordion-grid" data-open={Boolean(selectedMember)}>
                    <div className="accordion-inner">
                      {drawerMember && (
                        <div key={drawerMember.id} className="vg-detail-box enter-swap">
                          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                            <span style={{ fontSize: 13, fontWeight: 600 }}>{drawerMember.name}</span>
                            <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                              {selectedCharSnap
                                ? `${selectedCharSnap.transform.position.x.toFixed(1)}, ${selectedCharSnap.transform.position.z.toFixed(1)}`
                                : '未入场'}
                            </span>
                          </div>

                          <div
                            style={{
                              display: 'flex',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              fontSize: 11.5,
                              color: 'var(--text-secondary)',
                            }}
                          >
                            <span>{boundSet.has(drawerMember.id) ? '花园会话在线' : '未绑花园会话'}</span>
                            {selectedSeat && <span className="mono">{selectedSeat}</span>}
                          </div>

                          {drawerIsRemote ? (
                            <div className="vg-remote-readonly">
                              <span className="vg-remote-tag">邮件远程唤醒</span>
                              <span>没有本机直连会话；仅通过邮件唤醒，不参与花园呼叫 / 入场，也不能绑定本机 Unity 模型。</span>
                            </div>
                          ) : (
                            <>
                              <div style={{ display: 'flex', gap: 6 }}>
                                {presenceMap.get(drawerMember.id) === 'present' ? (
                                  <button
                                    type="button"
                                    className="ghost-btn danger"
                                    style={{ flex: 1, padding: '5px 8px', fontSize: 12 }}
                                    disabled={!serviceRunning}
                                    onClick={() => void onRemoveMember(drawerMember.id)}
                                  >
                                    请出
                                  </button>
                                ) : (
                                  <>
                                    <button
                                      type="button"
                                      className="primary-btn"
                                      style={{ flex: 1, padding: '5px 8px', fontSize: 12 }}
                                      disabled={!serviceRunning || presenceMap.get(drawerMember.id) === 'calling'}
                                      onClick={() => void onCallMember(drawerMember.id)}
                                    >
                                      {presenceMap.get(drawerMember.id) === 'calling' ? '呼叫中…' : '呼叫进场'}
                                    </button>
                                    <button
                                      type="button"
                                      className="ghost-btn"
                                      style={{ padding: '5px 9px', fontSize: 12 }}
                                      disabled={!serviceRunning}
                                      title="直接放入 2D 沙盘测试"
                                      onClick={() => void onSpawnMember(drawerMember.id)}
                                    >
                                      放置
                                    </button>
                                  </>
                                )}
                              </div>

                              {/* Unity 模型名：成员卡 agentId → Unity 模型名映射的展示与编辑（/v1/config/members） */}
                              <div className="vg-model-binding">
                                <div className="vg-model-binding-title">
                                  <span>Unity 模型名</span>
                                  <span className="vg-model-binding-current mono" title={drawerUnityModel || '未绑定'}>
                                    {drawerMember.id} → {drawerUnityModel || '未绑定'}
                                  </span>
                                </div>
                                <div className="vg-model-binding-row">
                                  <input
                                    type="text"
                                    className="vg-model-binding-input"
                                    value={modelDraft}
                                    placeholder="例如模型名，留空=解除绑定"
                                    aria-label="Unity 模型名"
                                    spellCheck={false}
                                    onChange={(e) => setModelDraft(e.target.value)}
                                    onKeyDown={(e) => {
                                      if (e.key === 'Enter') submitModelName();
                                    }}
                                  />
                                  <button
                                    type="button"
                                    className="primary-btn"
                                    style={{ padding: '5px 9px', fontSize: 12 }}
                                    disabled={!serviceRunning || savingModel}
                                    onClick={submitModelName}
                                  >
                                    {savingModel ? '保存中…' : '保存'}
                                  </button>
                                </div>
                                <div className="vg-model-binding-actions">
                                  <button
                                    type="button"
                                    className="ghost-btn danger"
                                    style={{ padding: '4px 8px', fontSize: 11.5 }}
                                    disabled={!serviceRunning || savingModel || !drawerUnityModel}
                                    title="清空并解除该成员的 Unity 模型绑定"
                                    onClick={() => {
                                      if (savingModel) return;
                                      setModelDraft('');
                                      setSavingModel(true);
                                      void onSaveModelName(drawerMember.id, '').finally(() => setSavingModel(false));
                                    }}
                                  >
                                    清空解绑
                                  </button>
                                  <span className="vg-model-binding-hint">保存后立即热同步 Unity，无需重启花园</span>
                                </div>
                              </div>
                            </>
                          )}

                          {!drawerIsRemote && (
                            <>
                              {/* 内嵌手风琴 音色子菜单 */}
                              <button
                                type="button"
                                className="ghost-btn"
                                style={{
                                  width: '100%',
                                  justifyContent: 'space-between',
                                  padding: '6px 9px',
                                  fontSize: 12,
                                }}
                                aria-expanded={voiceOpen}
                                onClick={() => setVoiceOpen((v) => !v)}
                              >
                                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                                  <Volume2 size={13} />
                                  <span>音色</span>
                                </span>
                                <ChevronRight
                                  size={13}
                                  className="vg-chevron-right"
                                  data-open={voiceOpen || undefined}
                                />
                              </button>

                              <div className="accordion-grid" data-open={voiceOpen}>
                                <div className="accordion-inner">
                                  <div className="vg-voice-sub">
                                <div className="segmented" style={{ width: '100%', justifyContent: 'space-between' }}>
                                  <button
                                    type="button"
                                    className={`segmented-btn ${voiceDraft.mode === 'builtin' ? 'active' : ''}`}
                                    style={{ flex: 1, padding: '4px 6px', fontSize: 11.5 }}
                                    onClick={() => {
                                      const first = voices?.voices?.find((v) => v.mode === 'builtin')?.voiceId ?? '';
                                      setVoiceDraft((d) => ({ ...d, mode: 'builtin', voiceId: first }));
                                    }}
                                  >
                                    内置
                                  </button>
                                  <button
                                    type="button"
                                    className={`segmented-btn ${voiceDraft.mode === 'custom' ? 'active' : ''}`}
                                    style={{ flex: 1, padding: '4px 6px', fontSize: 11.5 }}
                                    onClick={() => {
                                      const first = voices?.voices?.find((v) => v.mode === 'custom')?.voiceId ?? '';
                                      setVoiceDraft((d) => ({ ...d, mode: 'custom', voiceId: first }));
                                    }}
                                  >
                                    自定义
                                  </button>
                                </div>

                                <UcGlassSelect
                                  ariaLabel="音色"
                                  disabled={filteredVoices.length === 0}
                                  value={voiceDraft.voiceId}
                                  options={
                                    filteredVoices.length === 0
                                      ? [{ value: '', label: '无可用音色文件' }]
                                      : filteredVoices.map((v) => ({
                                          value: v.voiceId,
                                          label: v.voiceId,
                                        }))
                                  }
                                  onChange={(v) => setVoiceDraft((d) => ({ ...d, voiceId: v }))}
                                />

                                {resolvedVoice?.fellBack && (
                                  <div style={{ fontSize: 11, color: 'var(--accent-amber)' }}>
                                    已回退：{resolvedVoice.fallbackReason || resolvedVoice.resolvedVoiceId}
                                  </div>
                                )}

                                <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                                  <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
                                    <span>语速</span>
                                    <span className="mono">{voiceDraft.speed.toFixed(2)}x</span>
                                  </div>
                                  <input
                                    type="range"
                                    className="vg-range"
                                    min={0.5}
                                    max={2.0}
                                    step={0.05}
                                    value={voiceDraft.speed}
                                    onChange={(e) => setVoiceDraft((d) => ({ ...d, speed: Number(e.target.value) }))}
                                  />
                                </div>

                                <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                                  <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, color: 'var(--text-secondary)' }}>
                                    <span>音量</span>
                                    <span className="mono">{Math.round(voiceDraft.volume * 100)}%</span>
                                  </div>
                                  <input
                                    type="range"
                                    className="vg-range"
                                    min={0}
                                    max={1.0}
                                    step={0.05}
                                    value={Math.min(1, Math.max(0, voiceDraft.volume))}
                                    onChange={(e) => setVoiceDraft((d) => ({ ...d, volume: Number(e.target.value) }))}
                                  />
                                </div>

                                <button
                                  type="button"
                                  className="primary-btn"
                                  style={{ width: '100%', padding: '5px 10px', fontSize: 12 }}
                                  disabled={!serviceRunning || savingVoice}
                                  onClick={async () => {
                                    setSavingVoice(true);
                                    try {
                                      await onSaveVoice(drawerMember.id, voiceDraft);
                                    } finally {
                                      setSavingVoice(false);
                                    }
                                  }}
                                >
                                  {savingVoice ? '保存中…' : '保存音色'}
                                </button>
                              </div>
                            </div>
                          </div>
                            </>
                          )}
                        </div>
                      )}
                    </div>
                  </div>

                  <div style={{ marginTop: 'auto', paddingTop: 6 }}>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ width: '100%', padding: '6px 10px', fontSize: 12 }}
                      onClick={onOpenWorkspaceModal}
                    >
                      花园工作区
                    </button>
                  </div>
                </>
              ) : (
                <>
                  <div className="vg-switch-row">
                    <span>并发模式</span>
                    <button
                      type="button"
                      className="toggle-switch"
                      role="switch"
                      aria-checked={Boolean(switches?.concurrencyMode)}
                      data-checked={switches?.concurrencyMode ? 'true' : 'false'}
                      disabled={!serviceRunning || busySwitch}
                      onClick={() =>
                        void onPatchSwitches({
                          concurrencyMode: !switches?.concurrencyMode,
                        })
                      }
                    />
                  </div>
                  {/* 2026-12-17：并发槽位实时状态 —— 开关开着也要 ≥2 位 AI 在场才会启用第二套生成核 */}
                  <div
                    data-testid="concurrency-status"
                    className="vg-concurrency-status"
                    style={{
                      fontSize: 11.5,
                      lineHeight: 1.45,
                      color: 'var(--text-muted)',
                      padding: '0 2px 2px',
                    }}
                  >
                    <div>
                      槽位：
                      <span className="mono" style={{ color: 'var(--text-secondary)' }}>
                        {activeSlots ?? 1}
                      </span>{' '}
                      套 · 在场 AI{' '}
                      <span className="mono" style={{ color: 'var(--text-secondary)' }}>
                        {presentAiCount ?? 0}
                      </span>{' '}
                      位
                    </div>
                    {(activeSlots ?? 1) >= 2 ? (
                      <div>生成核 2 份（各角色并行说话）；编解码器共用 1 份。</div>
                    ) : (
                      <div>
                        {switches?.concurrencyMode
                          ? '≥2 位 AI 在场时启用第二套生成核；当前单套串行。'
                          : '已关闭：所有角色共用 1 套生成核串行。'}
                      </div>
                    )}
                    {slotReason ? (
                      <div data-testid="concurrency-reason" style={{ opacity: 0.75 }}>
                        {slotReason}
                      </div>
                    ) : null}
                  </div>

                  <div className="vg-switch-row">
                    <span>随机唤醒</span>
                    <button
                      type="button"
                      className="toggle-switch"
                      role="switch"
                      aria-checked={Boolean(switches?.randomWake)}
                      data-checked={switches?.randomWake ? 'true' : 'false'}
                      disabled={!serviceRunning || busySwitch}
                      onClick={() => void onPatchSwitches({ randomWake: !switches?.randomWake })}
                    />
                  </div>

                  <div className="hairline" />

                  <div className="vg-switch-row">
                    <span>局域网端口</span>
                    <button
                      type="button"
                      className="toggle-switch"
                      role="switch"
                      aria-checked={Boolean(switches?.lanEnabled)}
                      data-checked={switches?.lanEnabled ? 'true' : 'false'}
                      disabled={!serviceRunning || busySwitch}
                      onClick={() => void onPatchSwitches({ lanEnabled: !switches?.lanEnabled }, true)}
                    />
                  </div>

                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 6,
                      padding: '7px 9px',
                      borderRadius: 'var(--radius-control)',
                      background: 'var(--surface-subtle)',
                      border: '1px solid var(--border-glass)',
                    }}
                  >
                    <span className="mono" style={{ fontSize: 11.5, overflow: 'hidden', textOverflow: 'ellipsis' }}>
                      {lanAddress}
                    </span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ padding: '3px 8px', fontSize: 11 }}
                      onClick={async () => {
                        try {
                          await copyText(lanAddress);
                          setCopiedLan(true);
                          onNotify('已复制地址');
                          window.setTimeout(() => setCopiedLan(false), 1600);
                        } catch {
                          onNotify('复制失败');
                        }
                      }}
                    >
                      {copiedLan ? <Check size={12} /> : <Copy size={12} />}
                      <span>{copiedLan ? '已复制' : '复制'}</span>
                    </button>
                  </div>

                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 6,
                      padding: '7px 9px',
                      borderRadius: 'var(--radius-control)',
                      background: 'var(--surface-subtle)',
                      border: '1px solid var(--border-glass)',
                    }}
                  >
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12 }}>
                      {extDetail?.firewall?.allowed ? (
                        <ShieldCheck size={14} color="var(--accent-green)" />
                      ) : (
                        <ShieldAlert size={14} color="var(--accent-amber)" />
                      )}
                      <span>{extDetail?.firewall?.allowed ? '防火墙已放行' : '防火墙未放行'}</span>
                    </span>
                    <button
                      type="button"
                      className="ghost-btn"
                      style={{ padding: '3px 8px', fontSize: 11 }}
                      onClick={onOpenFirewallModal}
                    >
                      命令
                    </button>
                  </div>
                </>
              )}
            </div>
          </section>
        )}

        {topPillPresence.present && (
          <button
            type="button"
            className="glass-island edge-right vg-right-pill vg-pill-anim"
            data-closing={topPillPresence.closing || undefined}
            style={{ position: 'absolute', top: 0, right: 0 }}
            title="展开成员与设置"
            onClick={onToggleTopCollapse}
          >
            <PanelRightOpen size={15} />
            <span>{tab === 'members' ? '成员' : '常规'}</span>
          </button>
        )}
      </div>

      {/* 右下独立 VR 模式槽位：独立收起/展开弹簧滑入与退场 */}
      <div className="vg-right-vr-slot enter-right" style={{ animationDelay: '55ms' }}>
        {vrCardPresence.present && (
          <section
            className="glass-island edge-right vg-right-vr-card vg-slide-right"
            data-closing={vrCardPresence.closing || undefined}
            aria-label="VR 模式"
          >
            <div className="vg-panel-head" style={{ paddingBottom: 8 }}>
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontSize: 13.5, fontWeight: 600 }}>
                <span className={vrMode ? 'status-dot online' : 'status-dot'} />
                <span>VR 模式</span>
              </span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={vrMode}
                  data-checked={vrMode ? 'true' : 'false'}
                  disabled={!serviceRunning || busySwitch}
                  onClick={() => void onPatchSwitches({ vrMode: !vrMode }, !vrMode && Boolean(switches?.lanEnabled))}
                />
                <button
                  type="button"
                  className="icon-btn"
                  title="收起 VR 卡片"
                  onClick={onToggleVrCollapse}
                >
                  <PanelRightClose size={15} />
                </button>
              </div>
            </div>

            <div style={{ padding: '0 12px 12px', display: 'flex', flexDirection: 'column', gap: 8 }}>
              <div className="vg-vr-subbox">
                {([
                  ['speechInput', 'speech_input', '语音输入'],
                  ['speechOutput', 'speech_output', '语音输出'],
                  ['motion', 'motion', '动作生成'],
                ] as Array<[keyof Pick<GardenSwitches, 'speechInput' | 'speechOutput' | 'motion'>, string, string]>).map(
                  ([field, role, label]) => {
                    const checked = Boolean(switches?.[field]);
                    const configured = modelConfigured.get(role) ?? false;
                    return (
                      <div key={field} className="vg-switch-row muted">
                        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                          <span>{label}</span>
                          <span
                            className={configured && checked ? 'status-dot online' : 'status-dot'}
                            style={{ width: 5, height: 5 }}
                            title={configured ? '已配置' : '未配置模型'}
                          />
                        </span>
                        <button
                          type="button"
                          className="toggle-switch"
                          role="switch"
                          aria-checked={checked}
                          data-checked={checked ? 'true' : 'false'}
                          disabled={!serviceRunning || busySwitch}
                          onClick={() => void onPatchSwitches({ [field]: !checked })}
                        />
                      </div>
                    );
                  },
                )}
              </div>

              <div className="vg-switch-row" style={{ padding: '2px 2px 0' }}>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <Radio size={13} color="var(--text-secondary)" />
                  <span>听觉路由</span>
                </span>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={hearingLocked ? true : Boolean(switches?.hearingRouting)}
                  data-checked={hearingLocked || switches?.hearingRouting ? 'true' : 'false'}
                  disabled={!serviceRunning || busySwitch || hearingLocked}
                  title={hearingLocked ? 'VR 模式期间固定开启' : '切换听觉路由'}
                  onClick={() => void onPatchSwitches({ hearingRouting: !switches?.hearingRouting })}
                />
              </div>
            </div>
          </section>
        )}

        {vrPillPresence.present && (
          <button
            type="button"
            className="glass-island edge-right vg-right-pill vg-pill-anim"
            data-closing={vrPillPresence.closing || undefined}
            style={{ position: vrCardPresence.present ? 'absolute' : 'relative', bottom: 0, right: 0 }}
            title="展开 VR 模式"
            onClick={onToggleVrCollapse}
          >
            <span className={vrMode ? 'status-dot online' : 'status-dot'} />
            <span>VR</span>
            <PanelRightOpen size={14} />
          </button>
        )}
      </div>
    </div>
  );
}
