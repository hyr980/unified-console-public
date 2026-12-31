import { useEffect, useMemo, useRef, useState } from 'react';
import { ArrowDown, ChevronDown, Copy, Search, Trash2, X } from 'lucide-react';
import { resolveWorkspacePaths, runShellCommand } from '../api/client';
import { copyText } from '../utils/clipboard';
import type { LogEntry, ServiceId } from '../api/types';

interface LogsPageProps {
  navCollapsed: boolean;
  hasVrGarden?: boolean;
  logs: LogEntry[];
  onClearLogs: () => void;
  onAppendLog: (entry: Omit<LogEntry, 'seq'>) => void;
  onNotify: (msg: string) => void;
}

const BASE_SERVICE_FILTERS: Array<{ id: 'all' | ServiceId; label: string }> = [
  { id: 'all', label: '全部' },
  { id: 'control', label: '控制面' },
  { id: 'office', label: '办公室' },
  { id: 'memory', label: '记忆库' },
  { id: 'git', label: 'Git' },
  { id: 'media', label: '媒体账号' },
];

// 命中区扩展（2026-12-10）：共用的 `.hit-40` 已归并到 global.css，这里只留 LogsPage 独有的两条。
// - 22×22 的日志行复制按钮 → 40×32：行高至少 22+8(行内边距)+3(行间距)=33px，
//   上下相邻两个按钮之间只剩 ≥11px，竖向各扩 5px 正好不重叠；扩到 40px 需要各 9px，
//   下一行的按钮会抢走上行按钮下方 7px 的点击（复制错行），所以竖向只到 32px。
// - 终端标题栏改成真 <button> 后，全局 button:active 的 scale(0.95) 会让整条栏缩一下，这里关掉。
const HIT_AREA_CSS = `
.hit-40.hit-40-log::after { inset: -5px -9px; }
.term-bar-toggle:active:not(:disabled) { transform: none; }
.term-bar-toggle:hover:not(:disabled) { filter: none; }
`;

export function LogsPage({
  navCollapsed,
  hasVrGarden = false,
  logs,
  onClearLogs,
  onAppendLog,
  onNotify,
}: LogsPageProps) {
  const [filter, setFilter] = useState<'all' | ServiceId>('all');
  const serviceFilters = useMemo(
    () =>
      hasVrGarden
        ? [...BASE_SERVICE_FILTERS, { id: 'vr-garden' as ServiceId, label: 'VR 花园' }]
        : BASE_SERVICE_FILTERS,
    [hasVrGarden],
  );
  const [query, setQuery] = useState('');
  const [live, setLive] = useState(true);
  const [expandedSeq, setExpandedSeq] = useState<number | null>(null);

  // Managed Terminal state
  const [termCollapsed, setTermCollapsed] = useState(false);
  const [termInput, setTermInput] = useState('');
  const [termHistory, setTermHistory] = useState<string[]>([]);
  const [historyIdx, setHistoryIdx] = useState(-1);
  const [termLines, setTermLines] = useState<string[]>([
    'UC managed shell · ready',
  ]);
  const [workspaceRoot, setWorkspaceRoot] = useState<string>('workspace');

  useEffect(() => {
    resolveWorkspacePaths().then((p) => {
      if (p?.workspaceRoot) setWorkspaceRoot(p.workspaceRoot);
    });
  }, []);

  const logScrollRef = useRef<HTMLDivElement | null>(null);
  const termScrollRef = useRef<HTMLDivElement | null>(null);

  const visibleLogs = useMemo(() => {
    const q = query.trim().toLowerCase();
    return logs.filter((l) => {
      if (filter !== 'all' && l.service !== filter) return false;
      if (q && !l.message.toLowerCase().includes(q) && !l.service.includes(q)) return false;
      return true;
    });
  }, [logs, filter, query]);

  useEffect(() => {
    if (live && logScrollRef.current) {
      logScrollRef.current.scrollTop = logScrollRef.current.scrollHeight;
    }
  }, [visibleLogs.length, live]);

  useEffect(() => {
    if (termScrollRef.current) {
      termScrollRef.current.scrollTop = termScrollRef.current.scrollHeight;
    }
  }, [termLines.length]);

  function handleLogScroll() {
    const el = logScrollRef.current;
    if (!el) return;
    const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 28;
    if (!atBottom && live) setLive(false);
  }

  function scrollToLatest() {
    setLive(true);
    if (logScrollRef.current) {
      logScrollRef.current.scrollTo({ top: logScrollRef.current.scrollHeight, behavior: 'smooth' });
    }
  }

  // ⚠️ 2026-12-09 修：终端命令串行执行。
  // 原先连按 Enter 会并发跑多条命令，输出交错在一起分不清哪行属于哪条。
  const runningRef = useRef(false);
  const [running, setRunning] = useState(false);

  async function runCommand() {
    if (runningRef.current) return;
    const cmd = termInput.trim();
    if (!cmd) return;
    setTermHistory((prev) => [cmd, ...prev]);
    setHistoryIdx(-1);
    setTermInput('');
    if (cmd === 'clear' || cmd === 'cls') {
      setTermLines([]);
      return;
    }
    runningRef.current = true;
    setRunning(true);
    try {
      const now = new Date().toTimeString().slice(0, 8);
      setTermLines((prev) => [...prev, `❯ ${cmd}`]);
      const redactedCmd = cmd
        .replace(/(Bearer\s+)\S+/gi, '$1[REDACTED]')
        .replace(/((?:--?(?:token|password|passwd|secret|api[-_]?key)|(?:TOKEN|PASSWORD|SECRET|API_KEY))\s*[=:]?\s*)\S+/gi, '$1[REDACTED]')
        .slice(0, 120);
      onAppendLog({ ts: now, service: 'control', level: 'INFO', message: `shell exec: ${redactedCmd}${cmd.length > 120 ? '…' : ''}` });
      const res = await runShellCommand(cmd, workspaceRoot === 'workspace' ? undefined : workspaceRoot);
      const outLines = [
        ...res.stdout.split(/\r?\n/).filter((l) => l.length > 0),
        ...res.stderr.split(/\r?\n/).filter((l) => l.length > 0).map((l) => `[stderr] ${l}`),
      ];
      setTermLines((prev) => [
        ...prev,
        ...(outLines.length > 0 ? outLines : [res.ok ? `(exit 0)` : `(exit ${res.code})`]),
      ]);
    } finally {
      runningRef.current = false;
      setRunning(false);
    }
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
        zIndex: 'var(--z-page)',
        display: 'flex',
        justifyContent: 'center',
        transition: 'left 0.26s var(--spring)',
      }}
    >
      <style>{HIT_AREA_CSS}</style>
      <div
        style={{
          width: 'min(1040px, 100%)',
          height: '100%',
          display: 'flex',
          flexDirection: 'column',
          gap: 14,
        }}
      >
      {/* Top Main Island: Live Log Stream */}
      <section
        className="glass-island enter-top"
        style={{
          flex: termCollapsed ? 1 : 2.1,
          minHeight: 0,
          display: 'flex',
          flexDirection: 'column',
          position: 'relative',
          overflow: 'hidden',
        }}
      >
        <div
          style={{
            padding: '12px 16px',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 12,
            flexWrap: 'wrap',
          }}
        >
          <div className="segmented">
            {serviceFilters.map((s) => (
              <button
                key={s.id}
                className={`segmented-btn ${filter === s.id ? 'active' : ''}`}
                onClick={() => setFilter(s.id)}
              >
                {s.label}
              </button>
            ))}
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 6,
                padding: '5px 10px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--border-glass)',
              }}
            >
              <Search size={14} strokeWidth={1.8} color="var(--text-muted)" />
              <input
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="过滤日志…"
                aria-label="过滤日志"
                style={{ width: 120, background: 'transparent', border: 'none', fontSize: 12, boxShadow: 'none' }}
              />
              {query && (
                <button
                  type="button"
                  className="icon-btn"
                  aria-label="清空过滤词"
                  title="清空"
                  onClick={() => setQuery('')}
                  style={{ width: 18, height: 18, borderRadius: 'var(--radius-pill)' }}
                >
                  <X size={11} strokeWidth={2} />
                </button>
              )}
            </div>

            <button
              className="ghost-btn composer-chip"
              onClick={() => (live ? setLive(false) : scrollToLatest())}
              style={{ borderRadius: 'var(--radius-pill)', padding: '5px 11px' }}
            >
              <span className={`status-dot ${live ? 'online dot-pulse' : ''}`} />
              <span>实时</span>
            </button>

            <button className="icon-btn hit-40" title="清屏" onClick={onClearLogs}>
              <Trash2 size={14} strokeWidth={1.8} />
            </button>
          </div>
        </div>

        <div className="hairline" />

        <div
          ref={logScrollRef}
          onScroll={handleLogScroll}
          className="mono"
          style={{
            flex: 1,
            overflowY: 'auto',
            padding: '10px 14px 18px',
            fontSize: 12.5,
            lineHeight: 1.65,
            display: 'flex',
            flexDirection: 'column',
            gap: 3,
          }}
        >
          {visibleLogs.length === 0 && (
            <div
              className="fade-in"
              style={{
                flex: 1,
                display: 'grid',
                placeItems: 'center',
                color: 'var(--text-muted)',
                fontSize: 12.5,
                padding: '28px 12px',
              }}
            >
              {logs.length === 0 ? '暂无日志记录' : '当前筛选条件下没有匹配的日志'}
            </div>
          )}
          {visibleLogs.map((l) => {
            const expanded = expandedSeq === l.seq;
            const color =
              l.level === 'ERROR'
                ? 'var(--accent-red)'
                : l.level === 'WARN'
                  ? 'var(--accent-amber)'
                  : 'var(--text-primary)';
            return (
              <div
                key={l.seq}
                // ⚠️ 2026-12-09 修：原先是裸 div onClick —— 键盘完全无法展开/收起 meta，
                // 且拖选文字时也会误触展开。补 role/tabIndex/Enter+Space，并抑制拖选。
                role={l.meta ? 'button' : undefined}
                tabIndex={l.meta ? 0 : undefined}
                aria-expanded={l.meta ? expanded : undefined}
                onClick={() => {
                  if (!l.meta) return;
                  // 拖选文字时不触发展开
                  if ((window.getSelection()?.toString() ?? '').length > 0) return;
                  setExpandedSeq(expanded ? null : l.seq);
                }}
                onKeyDown={(e) => {
                  if (!l.meta) return;
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    setExpandedSeq(expanded ? null : l.seq);
                  }
                }}
                style={{
                  padding: '4px 8px',
                  borderRadius: 'var(--radius-sm)',
                  cursor: l.meta ? 'pointer' : 'default',
                  background: expanded ? 'var(--surface-input)' : 'transparent',
                  transition: 'background 0.16s ease',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'baseline', gap: 10 }}>
                  <span style={{ color: 'var(--text-muted)', flexShrink: 0 }}>{l.ts}</span>
                  <span style={{ color: 'var(--text-secondary)', width: 78, flexShrink: 0 }}>[{l.service}]</span>
                  <span className="bubble-selectable" style={{ color, flex: 1, wordBreak: 'break-word' }}>{l.message}</span>
                  <button
                    type="button"
                    className="icon-btn hit-40 hit-40-log"
                    style={{ width: 28, height: 28, opacity: 0.6 }}
                    aria-label="复制这条日志"
                    title="复制日志"
                    onClick={async (e) => {
                      e.stopPropagation();
                      // ⚠️ 2026-12-09 修：await + catch（原先没 await 没 catch，失败也提示已复制）
                      try {
                        await copyText(`${l.ts} [${l.service}] ${l.message}`);
                        onNotify('已复制日志行');
                      } catch (err) {
                        onNotify(`复制失败：${err instanceof Error ? err.message : '剪贴板不可用'}`);
                      }
                    }}
                  >
                    <Copy size={14} strokeWidth={1.8} aria-hidden />
                  </button>
                </div>
                {l.meta && (
                  <div className="accordion-grid" data-open={expanded}>
                    <div className="accordion-inner">
                      <pre
                        className="bubble-selectable"
                        style={{
                          margin: '6px 0 4px 164px',
                          padding: '8px 10px',
                          borderRadius: 'var(--radius-sm)',
                          background: 'var(--surface-subtle)',
                          color: 'var(--accent-blue)',
                          fontSize: 11.5,
                          overflowX: 'auto',
                        }}
                      >
                        {JSON.stringify(l.meta, null, 2)}
                      </pre>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>

        {!live && (
          <button
            className="glass-island-strong enter-bottom-center"
            onClick={scrollToLatest}
            style={{
              position: 'absolute',
              bottom: 14,
              left: '50%',
              padding: '6px 14px',
              borderRadius: 'var(--radius-pill)',
              display: 'inline-flex',
              alignItems: 'center',
              gap: 6,
              fontSize: 12,
              color: 'var(--text-primary)',
            }}
          >
            <span>回到底部</span>
            <ArrowDown size={14} strokeWidth={1.8} />
          </button>
        )}
      </section>

      {/* Bottom Collapsible Island: Managed Terminal */}
      <section
        className="enter-bottom"
        style={{
          height: termCollapsed ? 48 : 240,
          animationDelay: '0.05s',
          flexShrink: 0,
          background: 'var(--bg-terminal)',
          backdropFilter: 'var(--blur-glass)',
          border: '1px solid var(--border-glass)',
          boxShadow: 'var(--shadow-island)',
          borderRadius: 'var(--radius-island)',
          display: 'flex',
          flexDirection: 'column',
          overflow: 'hidden',
          transition: 'height 0.34s var(--spring)',
        }}
      >
        <div
          style={{
            height: 48,
            padding: '0 16px',
            display: 'flex',
            alignItems: 'center',
            position: 'relative',
            flexShrink: 0,
          }}
        >
          <button
            type="button"
            className="term-bar-toggle"
            aria-expanded={!termCollapsed}
            onClick={() => setTermCollapsed((v) => !v)}
            style={{
              width: '100%',
              height: '100%',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 10,
              background: 'transparent',
              border: 'none',
              textAlign: 'left',
              cursor: 'pointer',
              color: 'inherit',
              font: 'inherit',
            }}
          >
            <span style={{ display: 'flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
              <span style={{ fontWeight: 600, fontSize: 13 }}>终端</span>
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                {workspaceRoot}
              </span>
            </span>
            <span
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                justifyContent: 'center',
                width: 28,
                height: 28,
                flexShrink: 0,
                marginRight: !termCollapsed ? 32 : 0,
                transition: 'margin-right 0.28s var(--spring)',
              }}
            >
              <ChevronDown
                size={14}
                strokeWidth={1.8}
                aria-hidden="true"
                style={{
                  transform: termCollapsed ? 'rotate(180deg)' : 'rotate(0deg)',
                  transition: 'transform 0.28s var(--spring)',
                }}
              />
            </span>
          </button>
          {!termCollapsed && (
            <button
              className="icon-btn hit-40"
              title="清空终端"
              onClick={() => setTermLines([])}
              style={{ position: 'absolute', right: 16, top: 10, zIndex: 'var(--z-content)' }}
            >
              <Trash2 size={14} strokeWidth={1.8} />
            </button>
          )}
        </div>

        {!termCollapsed && (
          <>
            <div className="hairline" />
            <div
              ref={termScrollRef}
              className="mono"
              style={{
                flex: 1,
                overflowY: 'auto',
                padding: '10px 16px',
                fontSize: 12.5,
                lineHeight: 1.6,
                color: 'var(--text-secondary)',
              }}
            >
              {termLines.map((line, i) => (
                <div key={i} style={{ color: line.startsWith('❯') ? 'var(--text-primary)' : 'var(--text-secondary)' }}>
                  {line}
                </div>
              ))}
            </div>
            <div
              className="mono"
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                padding: '9px 16px',
                borderTop: '1px solid var(--hairline)',
                fontSize: 12.5,
              }}
            >
              <span style={{ color: 'var(--accent-blue)' }}>❯</span>
              <input
                value={termInput}
                aria-label="终端命令输入"
                aria-busy={running}
                onChange={(e) => setTermInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void runCommand();
                  if (e.key === 'ArrowUp' && termHistory.length > 0) {
                    const next = Math.min(termHistory.length - 1, historyIdx + 1);
                    setHistoryIdx(next);
                    setTermInput(termHistory[next]);
                  }
                  if (e.key === 'ArrowDown') {
                    const next = historyIdx - 1;
                    setHistoryIdx(next);
                    setTermInput(next < 0 ? '' : termHistory[next]);
                  }
                }}
                placeholder={running ? '上一条命令还在跑…' : '输入命令…'}
                style={{ flex: 1, background: 'transparent', border: 'none', color: 'var(--text-primary)' }}
              />
              {running && (
                <span style={{ fontSize: 11, color: 'var(--accent-amber)', flexShrink: 0 }}>运行中…</span>
              )}
            </div>
          </>
        )}
      </section>
      </div>
    </div>
  );
}
