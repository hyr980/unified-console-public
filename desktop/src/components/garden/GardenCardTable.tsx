import { useEffect, useMemo, useRef, useState } from 'react';
import { Crown, RotateCcw, X } from 'lucide-react';
import type { CardTableView } from '../../api/garden';
import { usePresence } from '../../hooks/usePresence';

interface GardenCardTableProps {
  open: boolean;
  cards: CardTableView | null;
  seated: boolean;
  bossName: string;
  memberNames: Record<string, string>;
  busy: boolean;
  onCardAction: (
    action:
      | { op: 'bid' }
      | { op: 'rob' }
      | { op: 'pass_bid' }
      | { op: 'play'; cards: string[] }
      | { op: 'pass' },
  ) => Promise<boolean>;
  onSitCardSeat: () => Promise<void>;
  onStand: () => Promise<void>;
  onClose: () => void;
}

interface ParsedCard {
  code: string;
  rank: string;
  suitSymbol: string;
  tone: 'black' | 'red' | 'joker-small' | 'joker-big';
}

function parseCard(code: string): ParsedCard {
  const up = code.toUpperCase();
  if (up === 'BJ') return { code: up, rank: '大王', suitSymbol: '★', tone: 'joker-big' };
  if (up === 'SJ') return { code: up, rank: '小王', suitSymbol: '☆', tone: 'joker-small' };
  const suit = up.slice(-1);
  const rank = up.slice(0, -1);
  if (suit === 'H') return { code: up, rank, suitSymbol: '♥', tone: 'red' };
  if (suit === 'D') return { code: up, rank, suitSymbol: '♦', tone: 'red' };
  if (suit === 'C') return { code: up, rank, suitSymbol: '♣', tone: 'black' };
  return { code: up, rank, suitSymbol: '♠', tone: 'black' };
}

function PokerCardFace({
  code,
  mini = false,
  selected = false,
  onMouseDown,
  onMouseEnter,
}: {
  code: string;
  mini?: boolean;
  selected?: boolean;
  onMouseDown?: () => void;
  onMouseEnter?: () => void;
}) {
  const c = parseCard(code);
  const cls = [
    'vg-poker-card',
    mini ? 'mini' : '',
    c.tone === 'red' ? 'red' : '',
    c.tone === 'joker-big' ? 'joker-big' : '',
    c.tone === 'joker-small' ? 'joker-small' : '',
    selected ? 'selected' : '',
  ]
    .filter(Boolean)
    .join(' ');
  return (
    <div className={cls} onMouseDown={onMouseDown} onMouseEnter={onMouseEnter}>
      <div className="vg-poker-corner">
        <span>{c.rank}</span>
        <span>{c.suitSymbol}</span>
      </div>
      <div className="vg-poker-pip">{c.suitSymbol}</div>
    </div>
  );
}

export function GardenCardTable({
  open,
  cards,
  seated,
  bossName,
  memberNames,
  busy,
  onCardAction,
  onSitCardSeat,
  onStand,
  onClose,
}: GardenCardTableProps) {
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const dragModeRef = useRef<'add' | 'remove' | null>(null);
  const presence = usePresence(open, 185);

  useEffect(() => {
    const onUp = () => {
      dragModeRef.current = null;
    };
    window.addEventListener('mouseup', onUp);
    return () => window.removeEventListener('mouseup', onUp);
  }, []);

  // 手牌变化时清理已出掉的选中态
  useEffect(() => {
    const handSet = new Set(cards?.hand ?? []);
    setSelected((prev) => {
      const next = new Set<string>();
      for (const c of prev) {
        if (handSet.has(c)) next.add(c);
      }
      return next.size === prev.size ? prev : next;
    });
  }, [cards?.hand]);

  const nameOf = (id?: string | null) => {
    if (!id) return '空座';
    if (id === 'player') return bossName || '我';
    return memberNames[id] || id;
  };

  const { leftSeat, rightSeat, mySeat } = useMemo(() => {
    const seats = cards?.seats ?? [];
    const myIdx = seats.findIndex((s) => s.characterId === 'player');
    if (myIdx >= 0 && seats.length === 3) {
      return {
        mySeat: seats[myIdx],
        rightSeat: seats[(myIdx + 1) % 3],
        leftSeat: seats[(myIdx + 2) % 3],
      };
    }
    return {
      leftSeat: seats[0] ?? null,
      rightSeat: seats[1] ?? null,
      mySeat: seats[2] ?? null,
    };
  }, [cards?.seats]);

  if (!presence.present) return null;

  const phase = cards?.phase ?? 'waiting';
  const isMyTurn = cards?.turn === 'player';
  const hasBidAlready = (cards?.bidHistory ?? []).some((b) => b.action === 'bid');

  return (
    <section
      className="glass-island-strong vg-card-dock vg-dock-anim"
      data-closing={presence.closing || undefined}
      aria-label="斗地主牌桌"
      onContextMenu={(e) => {
        e.preventDefault();
        setSelected(new Set());
      }}
    >
      {/* 顶栏：底牌 + 倍数 + 阶段 + 起身/关闭 */}
      <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10 }}>
        <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
          <span style={{ fontSize: 13, fontWeight: 600 }}>斗地主</span>
          <span
            className="mono"
            style={{
              padding: '2px 8px',
              borderRadius: 'var(--radius-pill)',
              fontSize: 11,
              background: 'rgba(251, 191, 36, 0.16)',
              color: 'var(--accent-amber)',
            }}
          >
            ×{cards?.multiplier ?? 1}
          </span>
          <div style={{ display: 'flex', alignItems: 'center', gap: 4 }}>
            {cards?.bottomCardsRevealed && cards.bottomCards.length > 0
              ? cards.bottomCards.map((c) => <PokerCardFace key={`b-${c}`} code={c} mini />)
              : [0, 1, 2].map((i) => (
                  <div
                    key={i}
                    style={{
                      width: 22,
                      height: 30,
                      borderRadius: 4,
                      background: 'var(--surface-input)',
                      border: '1px solid var(--border-glass)',
                    }}
                  />
                ))}
          </div>
        </div>

        <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
          {seated ? (
            <button
              type="button"
              className="ghost-btn"
              style={{ padding: '4px 10px', fontSize: 12 }}
              disabled={busy}
              onClick={() => void onStand()}
            >
              起身
            </button>
          ) : (
            <button
              type="button"
              className="primary-btn"
              style={{ padding: '4px 10px', fontSize: 12 }}
              disabled={busy}
              onClick={() => void onSitCardSeat()}
            >
              入座
            </button>
          )}
          <button type="button" className="icon-btn" onClick={onClose} title="收起牌桌">
            <X size={14} />
          </button>
        </div>
      </div>

      {/* 中部对局区 */}
      <div className="vg-card-arena">
        {[leftSeat].map((s, idx) => (
          <div key={`L-${idx}`} className={`vg-card-opp ${s?.isTurn ? 'turn' : ''}`}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 4 }}>
              <span style={{ minWidth: 0, fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {nameOf(s?.characterId)}
              </span>
              {s?.isLandlord && <Crown size={12} color="var(--accent-amber)" style={{ flexShrink: 0 }} />}
            </div>
            <div className="mono" style={{ color: 'var(--text-secondary)', fontSize: 11 }}>
              {s?.characterId ? `${s.cardsLeft} 张${s.passed ? ' · 不出' : ''}` : '等待入座'}
            </div>
          </div>
        ))}

        <div className="vg-card-felt">
          {phase === 'waiting' && (
            <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
              坐满 3 位自动开局（{(cards?.seats ?? []).filter((s) => s.characterId).length}/3）
            </span>
          )}
          {phase === 'bidding' && (
            <span style={{ fontSize: 12, color: 'var(--text-primary)' }}>
              叫地主 · 轮到 {nameOf(cards?.turn)}
            </span>
          )}
          {phase === 'playing' && (
            <>
              {cards?.lastPlay && cards.lastPlay.cards.length > 0 ? (
                <>
                  <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'center' }}>
                    {cards.lastPlay.cards.map((c) => (
                      <PokerCardFace key={`lp-${c}`} code={c} mini />
                    ))}
                  </div>
                  <span style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                    {nameOf(cards.lastPlay.by)} · {cards.lastPlay.pattern}
                  </span>
                </>
              ) : (
                <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                  轮到 {nameOf(cards?.turn)} 出牌
                </span>
              )}
            </>
          )}
          {phase === 'settled' && cards?.lastSettle && (
            <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--accent-green)' }}>
              {cards.lastSettle.landlordWon ? '地主胜' : '农民胜'} · ×{cards.lastSettle.multiplier}
            </span>
          )}
        </div>

        {[rightSeat].map((s, idx) => (
          <div key={`R-${idx}`} className={`vg-card-opp ${s?.isTurn ? 'turn' : ''}`}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 4 }}>
              <span style={{ minWidth: 0, fontWeight: 600, overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {nameOf(s?.characterId)}
              </span>
              {s?.isLandlord && <Crown size={12} color="var(--accent-amber)" style={{ flexShrink: 0 }} />}
            </div>
            <div className="mono" style={{ color: 'var(--text-secondary)', fontSize: 11 }}>
              {s?.characterId ? `${s.cardsLeft} 张${s.passed ? ' · 不出' : ''}` : '等待入座'}
            </div>
          </div>
        ))}
      </div>

      {/* 手牌与操作条 */}
      {seated && (cards?.hand?.length ?? 0) > 0 && (
        <div className="vg-hand-strip">
          {cards!.hand.map((code) => {
            const isSel = selected.has(code);
            return (
              <PokerCardFace
                key={code}
                code={code}
                selected={isSel}
                onMouseDown={() => {
                  const nextMode = isSel ? 'remove' : 'add';
                  dragModeRef.current = nextMode;
                  setSelected((prev) => {
                    const n = new Set(prev);
                    if (nextMode === 'add') n.add(code);
                    else n.delete(code);
                    return n;
                  });
                }}
                onMouseEnter={() => {
                  if (!dragModeRef.current) return;
                  setSelected((prev) => {
                    const n = new Set(prev);
                    if (dragModeRef.current === 'add') n.add(code);
                    else n.delete(code);
                    return n;
                  });
                }}
              />
            );
          })}
        </div>
      )}

      {seated && (
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12, color: 'var(--text-secondary)' }}>
            <span>{bossName || '我'}</span>
            {mySeat?.isLandlord && <Crown size={13} color="var(--accent-amber)" />}
            {cards?.myTurnDeadlineMs != null && isMyTurn && (
              <span className="mono" style={{ color: 'var(--accent-green)' }}>
                {Math.ceil(cards.myTurnDeadlineMs / 1000)}s
              </span>
            )}
          </span>

          <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
            {phase === 'bidding' && isMyTurn && (
              <>
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy}
                  onClick={() => void onCardAction({ op: 'pass_bid' })}
                >
                  不叫
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  disabled={busy}
                  onClick={() => void onCardAction({ op: hasBidAlready ? 'rob' : 'bid' })}
                >
                  {hasBidAlready ? '抢地主' : '叫地主'}
                </button>
              </>
            )}

            {phase === 'playing' && isMyTurn && (
              <>
                <button
                  type="button"
                  className="icon-btn"
                  title="重选"
                  disabled={selected.size === 0}
                  onClick={() => setSelected(new Set())}
                >
                  <RotateCcw size={14} />
                </button>
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busy || !cards?.lastPlay}
                  onClick={() => void onCardAction({ op: 'pass' })}
                >
                  不出
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  disabled={busy || selected.size === 0}
                  onClick={async () => {
                    const list = Array.from(selected);
                    const ok = await onCardAction({ op: 'play', cards: list });
                    if (ok) setSelected(new Set());
                  }}
                >
                  出牌 ({selected.size})
                </button>
              </>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
