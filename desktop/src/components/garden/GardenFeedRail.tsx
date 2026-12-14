import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Activity,
  MessageSquare,
  PanelLeftClose,
  PanelLeftOpen,
  Send,
  Spade,
  Sparkles,
  Users,
} from 'lucide-react';
import type { GodEventItem } from '../../api/garden';

interface GardenFeedRailProps {
  navCollapsed: boolean;
  collapsed: boolean;
  onToggleCollapse: () => void;
  events: GodEventItem[];
  lastSeenSeq: number;
  onMarkSeen: (seq: number) => void;
  bossName: string;
  memberNames: Record<string, string>;
  serviceRunning: boolean;
  sending: boolean;
  onSendSpeech: (text: string) => Promise<void>;
}

type FeedMode = 'chat' | 'events';
type EventFilter = 'all' | 'speech' | 'presence' | 'cards';

function eventPayload(ev: GodEventItem): Record<string, unknown> {
  return (ev.data ?? ev.detail ?? {}) as Record<string, unknown>;
}

function isSpeechEvent(ev: GodEventItem): boolean {
  const k = ev.kind.toLowerCase();
  if (k === 'routed') {
    const d = eventPayload(ev);
    return typeof d.speakerId === 'string' && typeof d.text === 'string';
  }
  return k.includes('speech') || k.includes('utter') || k.includes('reply') || k.includes('chat');
}

function isCardEvent(ev: GodEventItem): boolean {
  return ev.kind.toLowerCase().includes('card');
}

function isPresenceEvent(ev: GodEventItem): boolean {
  const k = ev.kind.toLowerCase();
  return k.includes('presence') || k.includes('call') || k.includes('move') || k.includes('wake');
}

function formatClock(raw: string): string {
  if (!raw) return '';
  if (raw.includes('T') && raw.length >= 16) {
    const d = new Date(raw);
    if (!Number.isNaN(d.getTime())) return d.toTimeString().slice(0, 5);
    return raw.slice(11, 16);
  }
  return raw.slice(0, 8);
}

function eventIcon(ev: GodEventItem) {
  if (isSpeechEvent(ev)) return <MessageSquare size={17} strokeWidth={2.1} />;
  if (isCardEvent(ev)) return <Spade size={17} strokeWidth={2.1} />;
  if (isPresenceEvent(ev)) return <Users size={17} strokeWidth={2.1} />;
  return <Sparkles size={17} strokeWidth={2.1} />;
}

function kindLabel(ev: GodEventItem): { text: string; cls: string } {
  if (isSpeechEvent(ev)) return { text: '对话', cls: 'speech' };
  if (isCardEvent(ev)) return { text: '牌桌', cls: 'cards' };
  if (isPresenceEvent(ev)) return { text: '动态', cls: '' };
  return { text: ev.kind || '事件', cls: '' };
}

export function GardenFeedRail({
  navCollapsed,
  collapsed,
  onToggleCollapse,
  events,
  lastSeenSeq,
  onMarkSeen,
  bossName,
  memberNames,
  serviceRunning,
  sending,
  onSendSpeech,
}: GardenFeedRailProps) {
  const [mode, setMode] = useState<FeedMode>('chat');
  const [filter, setFilter] = useState<EventFilter>('all');
  const [draft, setDraft] = useState('');
  const inputRef = useRef<HTMLInputElement | null>(null);
  const scrollRef = useRef<HTMLDivElement | null>(null);

  const leftPx = navCollapsed ? 92 : 240;
  const latestSeq = events.length > 0 ? events[events.length - 1].seq : 0;

  useEffect(() => {
    if (!collapsed && latestSeq > lastSeenSeq) {
      onMarkSeen(latestSeq);
    }
  }, [collapsed, latestSeq, lastSeenSeq, onMarkSeen]);

  const chatItems = useMemo(() => {
    return events
      .filter((ev) => isSpeechEvent(ev))
      .map((ev) => {
        const d = eventPayload(ev);
        const speakerRaw = String(d.speakerId ?? d.characterId ?? d.speaker ?? '');
        const isMine =
          speakerRaw === 'player' ||
          speakerRaw === 'boss' ||
          ev.summary.startsWith('玩家') ||
          ev.summary.startsWith('调试：玩家');
        const text =
          typeof d.text === 'string' && d.text.trim()
            ? d.text.trim()
            : ev.summary.replace(/^[^：:]+[：:]\s*/, '');
        const speakerName = isMine
          ? bossName || '我'
          : memberNames[speakerRaw] || speakerRaw || '成员';
        return { seq: ev.seq, time: formatClock(ev.time), isMine, speakerName, text };
      });
  }, [events, bossName, memberNames]);

  const filteredEvents = useMemo(() => {
    return events.filter((ev) => {
      if (filter === 'all') return true;
      if (filter === 'speech') return isSpeechEvent(ev);
      if (filter === 'cards') return isCardEvent(ev);
      return isPresenceEvent(ev);
    });
  }, [events, filter]);

  useEffect(() => {
    if (!collapsed && scrollRef.current) {
      scrollRef.current.scrollTop = scrollRef.current.scrollHeight;
    }
  }, [collapsed, mode, chatItems.length, filteredEvents.length]);

  async function submitSpeech() {
    const clean = draft.trim();
    if (!clean || sending) return;
    setDraft('');
    await onSendSpeech(clean);
  }

  const collapsedStack = useMemo(() => [...events].reverse(), [events]);

  // 保持单个 <aside> 节点，让 width 268px ↔ 64px 完整执行弹簧过渡，并用 enter-left 做页面初入动效
  return (
    <aside
      className={`glass-island edge-left enter-left vg-feed-rail ${collapsed ? 'collapsed' : 'expanded'}`}
      style={{ left: leftPx }}
      aria-label="事件与聊天"
    >
      {collapsed ? (
        <div
          key="collapsed-view"
          className="enter-swap"
          style={{
            width: '100%',
            height: '100%',
            display: 'flex',
            flexDirection: 'column',
            alignItems: 'center',
          }}
        >
          <button
            type="button"
            className="icon-btn"
            title="展开事件与聊天"
            onClick={onToggleCollapse}
          >
            <PanelLeftOpen size={16} />
          </button>

          <div className="vg-collapsed-stack">
            {collapsedStack.map((ev) => {
              const fresh = ev.seq > lastSeenSeq;
              return (
                <button
                  key={ev.seq}
                  type="button"
                  className={`vg-event-squircle ${fresh ? 'fresh' : 'older'}`}
                  title={`${formatClock(ev.time)} · ${ev.summary}`}
                  onClick={() => {
                    setMode(isSpeechEvent(ev) ? 'chat' : 'events');
                    onToggleCollapse();
                  }}
                >
                  {eventIcon(ev)}
                  {fresh && <span className="vg-event-squircle-badge" />}
                </button>
              );
            })}
          </div>

          <div
            style={{
              paddingTop: 8,
              borderTop: '1px solid var(--hairline)',
              width: '100%',
              display: 'flex',
              justifyContent: 'center',
            }}
          >
            <button
              type="button"
              className="icon-btn"
              title="打开聊天输入"
              onClick={() => {
                setMode('chat');
                onToggleCollapse();
                window.setTimeout(() => inputRef.current?.focus(), 200);
              }}
            >
              <MessageSquare size={16} />
            </button>
          </div>
        </div>
      ) : (
        <div
          key="expanded-view"
          className="enter-swap"
          style={{
            width: '100%',
            height: '100%',
            display: 'flex',
            flexDirection: 'column',
            minHeight: 0,
          }}
        >
          <div className="vg-rail-head">
            <div className="segmented" style={{ padding: 2 }}>
              <button
                type="button"
                className={`segmented-btn ${mode === 'chat' ? 'active' : ''}`}
                style={{ padding: '4px 10px', fontSize: 12 }}
                onClick={() => setMode('chat')}
              >
                聊天
              </button>
              <button
                type="button"
                className={`segmented-btn ${mode === 'events' ? 'active' : ''}`}
                style={{ padding: '4px 10px', fontSize: 12 }}
                onClick={() => setMode('events')}
              >
                事件
              </button>
            </div>

            <button
              type="button"
              className="icon-btn"
              title="收起事件栏"
              onClick={onToggleCollapse}
            >
              <PanelLeftClose size={16} />
            </button>
          </div>

          <div className="accordion-grid" data-open={mode === 'events'}>
            <div className="accordion-inner">
              <div style={{ display: 'flex', gap: 4, padding: '0 12px 8px' }}>
                {([
                  ['all', '全部'],
                  ['speech', '对话'],
                  ['presence', '动态'],
                  ['cards', '牌桌'],
                ] as Array<[EventFilter, string]>).map(([id, label]) => (
                  <button
                    key={id}
                    type="button"
                    className={`vg-top-chip ${filter === id ? 'active' : ''}`}
                    style={{ height: 24, padding: '0 8px', fontSize: 11 }}
                    onClick={() => setFilter(id)}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>
          </div>

          <div className="hairline" />

          <div ref={scrollRef} key={`${mode}-${filter}`} className="vg-feed-scroll enter-swap">
            {mode === 'chat' ? (
              chatItems.length === 0 ? (
                <div style={{ flex: 1, display: 'grid', placeItems: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                  暂无对话
                </div>
              ) : (
                chatItems.map((c) => (
                  <div key={c.seq} className={`vg-chat-row ${c.isMine ? 'mine' : 'other'}`}>
                    <div className="vg-chat-meta">
                      <span>{c.speakerName}</span>
                      <span className="mono">{c.time}</span>
                    </div>
                    <div className="vg-chat-bubble bubble-selectable">{c.text}</div>
                  </div>
                ))
              )
            ) : filteredEvents.length === 0 ? (
              <div style={{ flex: 1, display: 'grid', placeItems: 'center', color: 'var(--text-muted)', fontSize: 12 }}>
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <Activity size={14} />
                  暂无事件
                </span>
              </div>
            ) : (
              filteredEvents.map((ev) => {
                const k = kindLabel(ev);
                return (
                  <div key={ev.seq} className="vg-event-item">
                    <div className="vg-event-head">
                      <span className={`vg-event-kind ${k.cls}`}>{k.text}</span>
                      <span className="mono">
                        #{ev.seq} · {formatClock(ev.time)}
                      </span>
                    </div>
                    <div className="vg-event-body bubble-selectable">{ev.summary}</div>
                  </div>
                );
              })
            )}
          </div>

          <div className="vg-composer">
            <input
              ref={inputRef}
              className="vg-composer-input"
              value={draft}
              disabled={!serviceRunning}
              onChange={(e) => setDraft(e.target.value)}
              placeholder={serviceRunning ? '在花园说话…' : '服务未启动'}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  void submitSpeech();
                }
              }}
            />
            <button
              type="button"
              className="icon-btn"
              title="发送"
              disabled={!serviceRunning || sending || !draft.trim()}
              onClick={() => void submitSpeech()}
            >
              <Send size={15} />
            </button>
          </div>
        </div>
      )}
    </aside>
  );
}
