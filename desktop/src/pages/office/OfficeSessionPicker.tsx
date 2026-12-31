import type { Dispatch, SetStateAction } from 'react';
import { RefreshCw, X, Search, Loader2, ChevronDown, ChevronRight, Folder } from 'lucide-react';
import { setWakeSync, type WakePurpose } from '../../api/client';
import type { AgentWorkspaceGroup, OfficeMember, OfficeV2MemberKind, OfficeV2RoomMember, OfficeV2Room } from '../../api/types';
import { formatSessionTime, type NonOfficePurpose } from './officeHelpers';

export interface SlotRow {
  agentId: string;
  name: string;
  short: string;
  avatarUrl?: string;
  online: boolean;
  kind: OfficeV2MemberKind;
  activeSessionId: string;
  handoverInProgress: boolean;
  handoverToken: string;
  wakeMode?: OfficeV2RoomMember['wake_mode'];
  legacyMember: OfficeMember | null;
  roomMember: OfficeV2RoomMember | null;
}

interface OfficeSessionPickerProps {
  pickerPresence: { present: boolean; value: SlotRow | null; closing: boolean };
  pickerMode: 'handover' | 'ext_sync';
  setPickerMode: Dispatch<SetStateAction<'handover' | 'ext_sync'>>;
  slotById: Map<string, SlotRow>;
  activeRoom: OfficeV2Room;
  membersLoadedRoom: string | null;
  bindSource: string;
  bindLoading: boolean;
  bindWorkspaces: AgentWorkspaceGroup[];
  filteredBindWorkspaces: AgentWorkspaceGroup[];
  otherBindWorkspaces: AgentWorkspaceGroup[];
  bindError: string;
  bindSearch: string;
  setBindSearch: Dispatch<SetStateAction<string>>;
  bindExpanded: Record<string, boolean>;
  setBindExpanded: Dispatch<SetStateAction<Record<string, boolean>>>;
  otherWsOpen: boolean;
  setOtherWsOpen: Dispatch<SetStateAction<boolean>>;
  bindingSessionId: string | null;
  setBindingSessionId: Dispatch<SetStateAction<string | null>>;
  gardenMediaSync: boolean;
  setGardenMediaSync: Dispatch<SetStateAction<boolean>>;
  syncBusy: boolean;
  setSyncBusy: Dispatch<SetStateAction<boolean>>;
  extPurpose: NonOfficePurpose;
  setExtPurpose: Dispatch<SetStateAction<NonOfficePurpose>>;
  extBindings: Record<NonOfficePurpose, string>;
  setExtBindings: Dispatch<SetStateAction<Record<NonOfficePurpose, string>>>;
  loadMemberWorkspaces: (agentId: string, currentSessionId: string) => Promise<void>;
  loadExtBindings: (agentId: string) => Promise<void>;
  closePicker: () => void;
  handleHandoverSelect: (slot: SlotRow, newSessionId: string, workspacePath?: string) => Promise<void>;
  onBindSession: (memberId: string, sessionId: string, workspace?: string, purpose?: WakePurpose) => Promise<boolean>;
}

export function OfficeSessionPicker({
  pickerPresence,
  pickerMode,
  setPickerMode,
  slotById,
  activeRoom,
  membersLoadedRoom,
  bindSource,
  bindLoading,
  bindWorkspaces,
  filteredBindWorkspaces,
  otherBindWorkspaces,
  bindError,
  bindSearch,
  setBindSearch,
  bindExpanded,
  setBindExpanded,
  otherWsOpen,
  setOtherWsOpen,
  bindingSessionId,
  setBindingSessionId,
  gardenMediaSync,
  setGardenMediaSync,
  syncBusy,
  setSyncBusy,
  extPurpose,
  setExtPurpose,
  extBindings,
  setExtBindings,
  loadMemberWorkspaces,
  loadExtBindings,
  closePicker,
  handleHandoverSelect,
  onBindSession,
}: OfficeSessionPickerProps) {
  return (<>
      {pickerPresence.present && pickerPresence.value && (() => {
        // M6: the open picker must not trust the snapshot captured when it opened.
        // Prefer the live slot for this agent from the latest loaded room members.
        const slotForPicker = slotById.get(pickerPresence.value.agentId);
        const pickerLive = slotForPicker ?? pickerPresence.value;
        const pickerMembersReady =
          pickerMode !== 'handover' ||
          (membersLoadedRoom === activeRoom.id && slotById.has(pickerPresence.value.agentId));
        return (
        <div
          className="backdrop-in"
          data-closing={pickerPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          onClick={(e) => {
            if (e.target === e.currentTarget) closePicker();
          }}
          style={{
            position: 'fixed',
            inset: 0,
            zIndex: 'var(--z-modal-nested)',
            pointerEvents: 'auto',
            background: 'var(--backdrop-scrim-soft)',
            backdropFilter: 'blur(10px)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-pop"
            onClick={(e) => e.stopPropagation()}
            style={{
              width: 'min(520px, 88vw)',
              maxHeight: '76vh',
              borderRadius: 'var(--radius-island)',
              padding: '15px 17px 17px',
              display: 'flex',
              flexDirection: 'column',
              gap: 10,
              border: '1px solid var(--border-glass)',
            }}
          >
            {/* Header */}
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
              <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                <span style={{ fontWeight: 600, fontSize: 13.5 }}>
                  {pickerLive.name} · {pickerMode === 'handover' ? '选择会话' : '花园与媒体'}
                </span>
                {bindSource && (
                  <span
                    style={{
                      fontSize: 10,
                      padding: '1px 6px',
                      borderRadius: 'var(--radius-pill)',
                      background: 'var(--surface-chip)',
                      color: 'var(--text-secondary)',
                    }}
                  >
                    {bindSource === 'plugin-live' ? '实时' : bindSource === 'plugin-cache' ? '缓存' : '已登记'}
                  </span>
                )}
              </div>
              <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
                <button
                  type="button"
                  className="icon-btn"
                  title="刷新"
                  onClick={() => void loadMemberWorkspaces(pickerLive.agentId, pickerLive.activeSessionId)}
                >
                  <RefreshCw size={13} className={bindLoading ? 'uc-spin' : undefined} />
                </button>
                <button type="button" className="icon-btn" onClick={closePicker}>
                  <X size={14} />
                </button>
              </div>
            </div>

            <div className="hairline" />

            {/* Mode Switcher inside Binding Modal (Current Room Session vs Garden↔Media Sync) */}
            {pickerLive.kind === 'local' && (
              <div className="office-btn-grid-2">
                <button
                  type="button"
                  className="ghost-btn"
                  aria-pressed={pickerMode === 'handover'}
                  style={
                    pickerMode === 'handover'
                      ? { borderColor: 'var(--accent-blue)', background: 'var(--accent-blue-soft)', color: 'var(--accent-blue)' }
                      : undefined
                  }
                  onClick={() => setPickerMode('handover')}
                >
                  当前房间会话
                </button>
                <button
                  type="button"
                  className="ghost-btn"
                  aria-pressed={pickerMode === 'ext_sync'}
                  style={
                    pickerMode === 'ext_sync'
                      ? { borderColor: 'var(--accent-blue)', background: 'var(--accent-blue-soft)', color: 'var(--accent-blue)' }
                      : undefined
                  }
                  onClick={() => {
                    setPickerMode('ext_sync');
                    void loadExtBindings(pickerLive.agentId);
                  }}
                >
                  花园与媒体
                </button>
              </div>
            )}

            {/* Garden ↔ Media sync ONLY (office sync removed completely) */}
            {pickerMode === 'ext_sync' && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 7 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span id="uc-sw-garden-media" style={{ fontSize: 12, fontWeight: 500, color: 'var(--text-secondary)' }}>
                    同步花园与媒体会话
                  </span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={gardenMediaSync}
                    aria-labelledby="uc-sw-garden-media"
                    data-checked={gardenMediaSync}
                    disabled={syncBusy}
                    onClick={async () => {
                      const id = pickerLive.agentId;
                      const next = !gardenMediaSync;
                      setSyncBusy(true);
                      const r = await setWakeSync(id, next);
                      setSyncBusy(false);
                      if (r.ok) setGardenMediaSync(next);
                    }}
                  />
                </div>
                {!gardenMediaSync && (
                  <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 6 }}>
                    {([
                      ['garden', '花园'],
                      ['media', '媒体'],
                    ] as const).map(([key, label]) => {
                      const active = extPurpose === key;
                      const bound = Boolean(extBindings[key]);
                      return (
                        <button
                          type="button"
                          key={key}
                          onClick={() => setExtPurpose(key)}
                          style={{
                            padding: '5px 8px',
                            borderRadius: 'var(--radius-control)',
                            fontSize: 12,
                            fontWeight: active ? 600 : 500,
                            border: active ? '1px solid var(--accent-blue)' : '1px solid var(--hairline)',
                            background: active ? 'var(--accent-blue-soft)' : 'var(--surface-subtle)',
                            color: active ? 'var(--accent-blue)' : 'var(--text-secondary)',
                            display: 'inline-flex',
                            alignItems: 'center',
                            justifyContent: 'center',
                            gap: 5,
                            cursor: 'pointer',
                          }}
                        >
                          <span className={`status-dot ${bound ? 'online' : ''}`} style={{ width: 6, height: 6 }} />
                          {label}
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
            )}

            {/* Search */}
            <div style={{ position: 'relative' }}>
              <Search
                size={12}
                style={{
                  position: 'absolute',
                  left: 11,
                  top: '50%',
                  transform: 'translateY(-50%)',
                  color: 'var(--text-muted)',
                }}
              />
              <input
                value={bindSearch}
                onChange={(e) => setBindSearch(e.target.value)}
                placeholder="搜索会话"
                style={{
                  width: '100%',
                  padding: '6px 12px 6px 30px',
                  borderRadius: 'var(--radius-pill)',
                  border: '1px solid var(--hairline)',
                  background: 'var(--surface-subtle)',
                  fontSize: 12,
                }}
              />
            </div>

            {/* Session List */}
            <div style={{ flex: 1, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 5 }}>
              {bindLoading && bindWorkspaces.length === 0 && (
                <div style={{ padding: '24px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                  <Loader2 size={13} className="uc-spin" />
                </div>
              )}
              {!bindLoading && bindError && (
                <div style={{ padding: '18px 0', textAlign: 'center', color: 'var(--accent-red)', fontSize: 12 }}>
                  {bindError}
                </div>
              )}
              {!bindLoading && !bindError && filteredBindWorkspaces.length === 0 && (
                <div style={{ padding: '24px 0', textAlign: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                  暂无可用会话
                </div>
              )}
              {filteredBindWorkspaces.map((ws) => {
                const wsKey = ws.path || ws.name;
                const isOpen = bindSearch.trim().length > 0 || (bindExpanded[wsKey] ?? filteredBindWorkspaces.length === 1);
                return (
                  <div key={wsKey} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                    <button
                      type="button"
                      className="composer-chip"
                      title={ws.path || ws.name}
                      onClick={() => setBindExpanded((prev) => ({ ...prev, [wsKey]: !isOpen }))}
                      style={{
                        width: '100%',
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 8,
                        padding: '6px 9px',
                        borderRadius: 'var(--radius-control)',
                        textAlign: 'left',
                      }}
                    >
                      <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                        {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                        <Folder size={12} color="var(--accent-blue)" />
                        <span style={{ fontSize: 12, fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                          {ws.name}
                        </span>
                      </span>
                      <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                        {ws.sessions.length}
                      </span>
                    </button>
                    <div className="accordion-grid" data-open={isOpen}>
                      <div className="accordion-inner">
                        <div style={{ paddingLeft: 16, display: 'flex', flexDirection: 'column', gap: 2 }}>
                          {ws.sessions.length === 0 ? (
                            <div style={{ padding: '6px 9px', fontSize: 11.5, color: 'var(--text-muted)' }}>
                              暂无会话
                            </div>
                          ) : ws.sessions.map((s) => {
                            const activePurpose: NonOfficePurpose = gardenMediaSync ? 'garden' : extPurpose;
                            const isBound =
                              pickerMode === 'handover'
                                ? pickerLive.activeSessionId === s.sessionId
                                : extBindings[activePurpose] === s.sessionId;
                            const isBusy = bindingSessionId === s.sessionId;
                            return (
                              <button
                                type="button"
                                key={s.sessionId}
                                className="composer-chip"
                                disabled={
                                  Boolean(bindingSessionId) ||
                                  (pickerMode === 'handover' && (isBound || !pickerMembersReady))
                                }
                                title={
                                  pickerMode === 'handover' && !pickerMembersReady
                                    ? '当前房间成员尚未加载完成'
                                    : undefined
                                }
                                onClick={async () => {
                                  if (pickerMode === 'handover') {
                                    // Submit the LIVE slot (latest loaded members), not the
                                    // snapshot captured when the picker opened.
                                    if (!pickerMembersReady) return;
                                    await handleHandoverSelect(pickerLive, s.sessionId, ws.path || '');
                                    return;
                                  }
                                  setBindingSessionId(s.sessionId);
                                  const ok = await onBindSession(
                                    pickerLive.agentId,
                                    s.sessionId,
                                    ws.path,
                                    activePurpose,
                                  );
                                  setBindingSessionId(null);
                                  if (ok) {
                                    if (gardenMediaSync) {
                                      setExtBindings({ garden: s.sessionId, media: s.sessionId });
                                      closePicker();
                                    } else {
                                      setExtBindings((prev) => ({ ...prev, [activePurpose]: s.sessionId }));
                                    }
                                  }
                                }}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 8,
                                  padding: '6px 9px',
                                  borderRadius: 'var(--radius-control)',
                                  background: isBound
                                    ? 'color-mix(in srgb, var(--accent-green) 10%, transparent)'
                                    : undefined,
                                  textAlign: 'left',
                                }}
                              >
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0, flex: 1 }}>
                                  {isBound && <span className="status-dot online" />}
                                  <span style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                    {s.title || s.sessionId}
                                  </span>
                                </span>
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                                  <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                                    {formatSessionTime(s.updatedAt || s.createdAt)}
                                  </span>
                                  {isBusy ? (
                                    <Loader2 size={11} className="uc-spin" />
                                  ) : isBound ? (
                                    <span style={{ fontSize: 10, color: 'var(--accent-green)' }}>当前</span>
                                  ) : null}
                                </span>
                              </button>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })}

              {otherBindWorkspaces.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 4, marginTop: 4 }}>
                  <div className="hairline" />
                  <button
                    type="button"
                    className="composer-chip"
                    onClick={() => setOtherWsOpen((v) => !v)}
                    style={{
                      width: '100%',
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 8,
                      padding: '5px 9px',
                      borderRadius: 'var(--radius-control)',
                      color: 'var(--text-muted)',
                      fontSize: 11.5,
                      textAlign: 'left',
                    }}
                  >
                    <span style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                      {otherWsOpen || bindSearch.trim().length > 0 ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                      <span>其他工作区</span>
                    </span>
                    <span className="mono" style={{ fontSize: 10 }}>{otherBindWorkspaces.length}</span>
                  </button>
                  <div className="accordion-grid" data-open={otherWsOpen || bindSearch.trim().length > 0}>
                    <div className="accordion-inner">
                      <div style={{ display: 'flex', flexDirection: 'column', gap: 3 }}>
                        {otherBindWorkspaces.map((ws) => {
                          const wsKey = `other:${ws.path || ws.name}`;
                          const isOpen = bindSearch.trim().length > 0 || Boolean(bindExpanded[wsKey]);
                          return (
                            <div key={wsKey} style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
                              <button
                                type="button"
                                className="composer-chip"
                                title={ws.path || ws.name}
                                onClick={() => setBindExpanded((prev) => ({ ...prev, [wsKey]: !isOpen }))}
                                style={{
                                  width: '100%',
                                  display: 'flex',
                                  alignItems: 'center',
                                  justifyContent: 'space-between',
                                  gap: 8,
                                  padding: '5px 9px',
                                  borderRadius: 'var(--radius-control)',
                                  color: 'var(--text-secondary)',
                                  textAlign: 'left',
                                }}
                              >
                                <span style={{ display: 'flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                                  {isOpen ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                                  <Folder size={12} color="var(--text-muted)" />
                                  <span style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                    {ws.name}
                                  </span>
                                </span>
                                <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>
                                  {ws.sessions.length}
                                </span>
                              </button>
                              <div className="accordion-grid" data-open={isOpen}>
                                <div className="accordion-inner">
                                  <div style={{ paddingLeft: 16, display: 'flex', flexDirection: 'column', gap: 2 }}>
                                    {ws.sessions.length === 0 ? (
                                      <div style={{ padding: '5px 9px', fontSize: 11, color: 'var(--text-muted)' }}>
                                        暂无会话
                                      </div>
                                    ) : ws.sessions.map((s) => (
                                      <button
                                        type="button"
                                        key={s.sessionId}
                                        disabled
                                        title={`路径与当前群聊不一致：${ws.path}`}
                                        style={{
                                          width: '100%',
                                          display: 'flex',
                                          alignItems: 'center',
                                          justifyContent: 'space-between',
                                          gap: 8,
                                          padding: '5px 9px',
                                          borderRadius: 'var(--radius-control)',
                                          opacity: 0.5,
                                          cursor: 'not-allowed',
                                          textAlign: 'left',
                                        }}
                                      >
                                        <span style={{ fontSize: 11.5, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                                          {s.title || s.sessionId}
                                        </span>
                                        <span className="mono" style={{ fontSize: 10, color: 'var(--text-muted)', flexShrink: 0 }}>
                                          {formatSessionTime(s.updatedAt || s.createdAt)}
                                        </span>
                                      </button>
                                    ))}
                                  </div>
                                </div>
                              </div>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                </div>
              )}
            </div>
          </div>
        </div>
        );
      })()}
  </>);
}
