import { useCallback, useEffect, useRef, useState } from 'react';
import {
  Archive,
  CheckCircle2,
  ChevronRight,
  Database,
  HardDrive,
  History,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  Sparkles,
  Trash2,
  Wrench,
  X,
} from 'lucide-react';
import {
  createDbSnapshot,
  deleteDbSnapshot,
  fetchDbOverview,
  fetchDbSnapshots,
  fetchRecentItemHistory,
  restoreDbSnapshot,
  restoreItemHistory,
  runDbCleanup,
  runDbMaintenance,
} from '../api/client';
import type {
  DbCleanupPayload,
  DbCleanupResponse,
  DbMaintenanceAction,
  DbMaintenanceResponse,
  DbOverviewResponse,
  DbSnapshotManifest,
  ItemHistoryEntry,
} from '../api/types';
import { usePresence } from '../hooks/usePresence';

type DbSubTab = 'overview' | 'snapshots' | 'cleanup' | 'history';

interface DatabaseManagerPanelProps {
  navCollapsed: boolean;
  permOpen: boolean;
  onNotify: (msg: string) => void;
  onDataChanged?: () => void;
}

function formatBytes(bytes?: number | null): string {
  const n = Number(bytes ?? 0);
  if (!Number.isFinite(n) || n <= 0) return '0 B';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function formatTs(ts?: number | null): string {
  if (!ts) return '—';
  const d = new Date(ts);
  if (Number.isNaN(d.getTime())) return '—';
  const pad = (x: number) => String(x).padStart(2, '0');
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

const ACTION_LABELS: Record<string, string> = {
  'static-merge': '静态合并',
  'static-merge-source': '合并退役',
  edit: '内容编辑',
  restore: '历史回滚',
};

const DB_GROUP_LABELS: Record<string, string> = {
  core: '核心库',
  memo: '永久备忘',
  emotion: '情绪分库',
};

/** UC-native numeric input without browser number spinners */
function NumericInput({
  value,
  onChange,
  width = 70,
  ariaLabel,
  placeholder,
}: {
  value: string;
  onChange: (next: string) => void;
  width?: number;
  ariaLabel: string;
  placeholder?: string;
}) {
  return (
    <input
      type="text"
      inputMode="numeric"
      aria-label={ariaLabel}
      placeholder={placeholder}
      className="mono"
      value={value}
      onChange={(e) => {
        const cleaned = e.target.value.replace(/[^\d]/g, '').slice(0, 7);
        onChange(cleaned);
      }}
      style={{
        width,
        padding: '5px 9px',
        borderRadius: 'var(--radius-sm)',
        background: 'var(--surface-input)',
        border: '1px solid var(--border-glass)',
        textAlign: 'right',
        fontSize: 12,
        fontVariantNumeric: 'tabular-nums',
      }}
    />
  );
}

export function DatabaseManagerPanel({
  navCollapsed,
  permOpen,
  onNotify,
  onDataChanged,
}: DatabaseManagerPanelProps) {
  const [tab, setTab] = useState<DbSubTab>('overview');
  const [loading, setLoading] = useState(true);
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const [overview, setOverview] = useState<DbOverviewResponse | null>(null);
  const [snapshots, setSnapshots] = useState<DbSnapshotManifest[]>([]);
  const [recentHistory, setRecentHistory] = useState<ItemHistoryEntry[]>([]);
  const [historyFilter, setHistoryFilter] = useState<string>('');

  const [expandedDbId, setExpandedDbId] = useState<string | null>('mem');
  const [lastCheckResult, setLastCheckResult] = useState<DbMaintenanceResponse | null>(null);

  // Snapshot creation form
  const [snapLabel, setSnapLabel] = useState('');
  const [snapScope, setSnapScope] = useState<'core' | 'all'>('core');
  const [snapMaxKeep, setSnapMaxKeep] = useState('10');
  const [confirmRestoreSnap, setConfirmRestoreSnap] = useState<DbSnapshotManifest | null>(null);
  const restoreModalPresence = usePresence(confirmRestoreSnap, 175);
  const [armedDeleteSnapId, setArmedDeleteSnapId] = useState<string | null>(null);
  const armTimerRef = useRef<number | null>(null);

  // Cleanup strategy form (always dry-run first)
  const [cleanToolCalls, setCleanToolCalls] = useState(true);
  const [toolCallsDays, setToolCallsDays] = useState('30');
  const [toolCallsMaxRows, setToolCallsMaxRows] = useState('5000');
  const [cleanEvents, setCleanEvents] = useState(true);
  const [eventsDays, setEventsDays] = useState('60');
  const [cleanAudit, setCleanAudit] = useState(false);
  const [auditDays, setAuditDays] = useState('180');
  const [cleanLegacyEmo, setCleanLegacyEmo] = useState(true);
  const [cleanLogs, setCleanLogs] = useState(true);
  const [logsDays, setLogsDays] = useState('14');
  const [cleanResiduals, setCleanResiduals] = useState(true);
  const [snapshotBeforeClean, setSnapshotBeforeClean] = useState(true);
  const [vacuumAfterClean, setVacuumAfterClean] = useState(true);
  const [cleanupPreview, setCleanupPreview] = useState<DbCleanupResponse | null>(null);

  // History inspect & restore
  const [expandedHistoryId, setExpandedHistoryId] = useState<number | null>(null);
  const [restoreSourcesMap, setRestoreSourcesMap] = useState<Record<number, boolean>>({});

  const loadAll = useCallback(
    async (opts?: { silent?: boolean; actionFilter?: string }) => {
      if (!opts?.silent) setLoading(true);
      setError(null);
      const act = opts?.actionFilter !== undefined ? opts.actionFilter : historyFilter;
      const [ovRes, snapRes, histRes] = await Promise.all([
        fetchDbOverview(),
        fetchDbSnapshots(),
        fetchRecentItemHistory(60, act || undefined),
      ]);
      if (ovRes.ok && ovRes.data?.ok) {
        setOverview(ovRes.data);
      } else {
        setError(ovRes.error || '无法读取数据库概览（记忆库可能离线或缺少内部凭条）');
      }
      if (snapRes.ok && snapRes.data?.ok) {
        setSnapshots(snapRes.data.snapshots ?? []);
      }
      if (histRes.ok && histRes.data?.ok) {
        setRecentHistory(histRes.data.items ?? []);
      }
      setLoading(false);
    },
    [historyFilter],
  );

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  useEffect(() => {
    if (!confirmRestoreSnap) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !busyAction) {
        e.stopPropagation();
        setConfirmRestoreSnap(null);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [confirmRestoreSnap, busyAction]);

  useEffect(() => {
    return () => {
      if (armTimerRef.current !== null) window.clearTimeout(armTimerRef.current);
    };
  }, []);

  async function handleMaintenance(action: DbMaintenanceAction, dbId?: string) {
    const key = `${action}:${dbId ?? 'all'}`;
    setBusyAction(key);
    try {
      const res = await runDbMaintenance(action, dbId);
      if (res.ok && res.data) {
        setLastCheckResult(res.data);
        const labelMap: Record<DbMaintenanceAction, string> = {
          integrity: '完整性体检',
          checkpoint: 'WAL 落盘',
          vacuum: 'VACUUM 瘦身',
          analyze: '索引统计刷新',
        };
        const totalFreed = res.data.results.reduce((acc, r) => acc + Math.max(0, r.freedBytes ?? 0), 0);
        onNotify(
          res.data.ok
            ? `${labelMap[action]}完成（${res.data.elapsedMs}ms${totalFreed > 0 ? `，回收 ${formatBytes(totalFreed)}` : ''}）`
            : `${labelMap[action]}发现异常，请查看明细`,
        );
        await loadAll({ silent: true });
      } else {
        onNotify(`操作失败：${res.error || res.data?.error || '未知错误'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  async function handleCreateSnapshot() {
    setBusyAction('snap:create');
    try {
      const keepNum = Number(snapMaxKeep);
      const res = await createDbSnapshot({
        label: snapLabel.trim(),
        scope: snapScope,
        maxKeep: Number.isFinite(keepNum) && keepNum >= 1 ? Math.floor(keepNum) : undefined,
      });
      if (res.ok && res.data?.ok && res.data.snapshot) {
        setSnapLabel('');
        const pruned = res.data.prunedSnapshotIds?.length ?? 0;
        onNotify(
          `已创建快照 ${res.data.snapshot.id}（${formatBytes(res.data.snapshot.totalBytes)}${pruned > 0 ? `，自动清理 ${pruned} 份旧快照` : ''}）`,
        );
        await loadAll({ silent: true });
      } else {
        onNotify(`创建快照失败：${res.error || res.data?.error || '未知错误'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  async function handleConfirmRestoreSnapshot() {
    if (!confirmRestoreSnap) return;
    const snap = confirmRestoreSnap;
    setBusyAction(`snap:restore:${snap.id}`);
    try {
      const res = await restoreDbSnapshot(snap.id);
      if (res.ok && res.data?.ok) {
        setConfirmRestoreSnap(null);
        onNotify(
          `已在线恢复 ${res.data.restoredDbs?.length ?? 0} 个库（已自动留存兜底快照 ${res.data.preRestoreSnapshotId ?? ''}）`,
        );
        onDataChanged?.();
        await loadAll({ silent: true });
      } else {
        onNotify(`恢复失败：${res.error || res.data?.error || '未知错误'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  function handleArmOrDeleteSnapshot(id: string) {
    if (armedDeleteSnapId !== id) {
      setArmedDeleteSnapId(id);
      if (armTimerRef.current !== null) window.clearTimeout(armTimerRef.current);
      armTimerRef.current = window.setTimeout(() => {
        setArmedDeleteSnapId(null);
      }, 3200);
      return;
    }
    setArmedDeleteSnapId(null);
    if (armTimerRef.current !== null) {
      window.clearTimeout(armTimerRef.current);
      armTimerRef.current = null;
    }
    void (async () => {
      setBusyAction(`snap:del:${id}`);
      try {
        const res = await deleteDbSnapshot(id);
        if (res.ok && res.data?.ok) {
          onNotify(`已删除快照 ${id}（释放 ${formatBytes(res.data.freedBytes)}）`);
          await loadAll({ silent: true });
        } else {
          onNotify(`删除快照失败：${res.error || res.data?.error || '未知错误'}`);
        }
      } finally {
        setBusyAction(null);
      }
    })();
  }

  function buildCleanupPayload(dryRun: boolean): DbCleanupPayload {
    const payload: DbCleanupPayload = {
      dryRun,
      snapshotBefore: snapshotBeforeClean,
      vacuumAfter: vacuumAfterClean,
      purgeLegacyEmoInMem: cleanLegacyEmo,
      purgeLegacyResiduals: cleanResiduals,
    };
    if (cleanToolCalls) {
      const d = Number(toolCallsDays);
      const m = Number(toolCallsMaxRows);
      payload.toolCalls = {
        ...(Number.isFinite(d) && d >= 1 ? { keepDays: Math.floor(d) } : {}),
        ...(Number.isFinite(m) && m >= 100 ? { keepMaxRows: Math.floor(m) } : {}),
      };
    }
    if (cleanEvents) {
      const d = Number(eventsDays);
      if (Number.isFinite(d) && d >= 7) payload.eventsKeepDays = Math.floor(d);
    }
    if (cleanAudit) {
      const d = Number(auditDays);
      if (Number.isFinite(d) && d >= 30) payload.auditKeepDays = Math.floor(d);
    }
    if (cleanLogs) {
      const d = Number(logsDays);
      if (Number.isFinite(d) && d >= 1) payload.logsKeepDays = Math.floor(d);
    }
    return payload;
  }

  async function handleCleanupPreview() {
    setBusyAction('cleanup:dry');
    try {
      const res = await runDbCleanup(buildCleanupPayload(true));
      if (res.ok && res.data?.ok) {
        setCleanupPreview(res.data);
        onNotify(
          `试算完成：预计清理 ${(res.data.estimatedRows ?? 0).toLocaleString()} 行、释放文件 ${formatBytes(res.data.estimatedFileBytes)}`,
        );
      } else {
        onNotify(`试算失败：${res.error || res.data?.error || '参数超出安全范围'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  async function handleCleanupExecute() {
    setBusyAction('cleanup:exec');
    try {
      const res = await runDbCleanup(buildCleanupPayload(false));
      if (res.ok && res.data?.ok) {
        setCleanupPreview(null);
        const totalFreed = Math.max(0, res.data.dbFreedBytes ?? 0) + (res.data.freedFileBytes ?? 0);
        onNotify(
          `清理完成：删除 ${(res.data.deletedRows ?? 0).toLocaleString()} 行与 ${res.data.deletedFiles ?? 0} 项旧文件，释放 ${formatBytes(totalFreed)}${res.data.preSnapshotId ? `（已自动备份 ${res.data.preSnapshotId}）` : ''}`,
        );
        onDataChanged?.();
        await loadAll({ silent: true });
      } else {
        onNotify(`清理失败：${res.error || res.data?.error || '未知错误'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  async function handleRestoreHistoryItem(entry: ItemHistoryEntry) {
    setBusyAction(`hist:restore:${entry.historyId}`);
    try {
      const restoreMergedSources =
        entry.action === 'static-merge'
          ? (restoreSourcesMap[entry.historyId] ?? true)
          : false;
      const res = await restoreItemHistory(entry.itemId, {
        historyId: entry.historyId,
        expectedVersion: entry.currentVersion ?? undefined,
        restoreMergedSources,
        reason: `从数据库管理面板回滚到历史快照 #${entry.historyId} (v${entry.version})`,
      });
      if (res.ok && res.data?.ok) {
        const revived = res.data.revivedSources?.length ?? 0;
        onNotify(
          `#${entry.itemId} 已恢复至旧 v${entry.version} 内容（现 v${res.data.newVersion}${revived > 0 ? `，同时恢复 ${revived} 条源记忆` : ''}）`,
        );
        onDataChanged?.();
        await loadAll({ silent: true });
      } else {
        onNotify(`回滚失败：${res.error || res.data?.error || '版本可能已变化'}`);
      }
    } finally {
      setBusyAction(null);
    }
  }

  const summary = overview?.summary;
  const totalDiskWithWal = (summary?.totalDbBytes ?? 0) + (summary?.totalWalBytes ?? 0);
  const leftOffset = navCollapsed ? 96 : 244;
  const rightOffset = permOpen ? 320 : 24;

  return (
    <>
    <main
      className="enter-swap"
      style={{
        position: 'fixed',
        top: 104,
        bottom: 16,
        left: leftOffset,
        right: rightOffset,
        display: 'flex',
        justifyContent: 'center',
        pointerEvents: 'none',
        transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
      }}
    >
      <div
        style={{
          width: 'min(920px, 100%)',
          height: '100%',
          display: 'flex',
          flexDirection: 'column',
          gap: 12,
          pointerEvents: 'auto',
          minHeight: 0,
        }}
      >
        {/* Header Island: Fixed Top KPI + Segmented Switcher */}
        <section
          className="glass-island"
          style={{ padding: '14px 18px', display: 'flex', flexDirection: 'column', gap: 12, flexShrink: 0 }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12, flexWrap: 'wrap' }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 9 }}>
              <span className={`status-dot ${error ? 'error' : overview ? 'online' : 'warn'}`} />
              <span style={{ fontSize: 14.5, fontWeight: 600 }}>数据库与存储管理</span>
              {overview?.dataRoot && (
                <span
                  className="mono"
                  title={overview.dataRoot}
                  style={{
                    fontSize: 11,
                    color: 'var(--text-muted)',
                    maxWidth: 260,
                    overflow: 'hidden',
                    textOverflow: 'ellipsis',
                    whiteSpace: 'nowrap',
                  }}
                >
                  {overview.dataRoot}
                </span>
              )}
            </div>

            <div style={{ display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={busyAction !== null}
                onClick={() => void handleMaintenance('integrity')}
                style={{ padding: '5px 11px', fontSize: 12 }}
              >
                <ShieldCheck size={13} className={busyAction === 'integrity:all' ? 'spin-icon' : undefined} />
                {busyAction === 'integrity:all' ? '体检中…' : '全库体检'}
              </button>
              <button
                type="button"
                className="ghost-btn"
                disabled={busyAction !== null}
                onClick={() => void handleMaintenance('checkpoint')}
                style={{ padding: '5px 11px', fontSize: 12 }}
              >
                <Wrench size={13} />
                {busyAction === 'checkpoint:all' ? '落盘中…' : 'WAL 落盘'}
              </button>
              <button
                type="button"
                className="ghost-btn"
                disabled={busyAction !== null}
                onClick={() => void handleMaintenance('vacuum')}
                style={{ padding: '5px 11px', fontSize: 12 }}
              >
                <Sparkles size={13} />
                {busyAction === 'vacuum:all' ? '瘦身中…' : '全库瘦身'}
              </button>
              <button
                type="button"
                className="icon-btn hit-40"
                aria-label="刷新数据库状态"
                title="刷新数据库状态"
                disabled={loading || busyAction !== null}
                onClick={() => void loadAll()}
              >
                <RefreshCw size={13} className={loading ? 'spin-icon' : undefined} />
              </button>
            </div>
          </div>

          <div
            style={{
              display: 'grid',
              gridTemplateColumns: 'repeat(auto-fit, minmax(185px, 1fr))',
              gap: 10,
            }}
          >
            {[
              {
                icon: Database,
                color: 'var(--accent-blue)',
                label: '活跃库 + WAL',
                value: summary ? formatBytes(totalDiskWithWal) : '—',
                sub: summary
                  ? `${summary.dbCount} 个库 · WAL ${formatBytes(summary.totalWalBytes)}`
                  : '等待数据',
              },
              {
                icon: HardDrive,
                color: 'var(--accent-amber)',
                label: '日志与旧残留',
                value: summary ? formatBytes(summary.logsBytes + summary.residualsBytes) : '—',
                sub: summary
                  ? `${summary.logsFiles} 日志 · ${summary.residualsCount} 旧残留`
                  : '等待数据',
              },
              {
                icon: Archive,
                color: 'var(--accent-green)',
                label: '在线一致性快照',
                value: summary ? `${summary.snapshotsCount} 份` : '—',
                sub: summary ? `共 ${formatBytes(summary.snapshotsBytes)}` : '等待数据',
              },
              {
                icon: History,
                color: 'var(--text-primary)',
                label: '库内版本快照',
                value: summary ? `${summary.itemHistoryRows.toLocaleString()} 条` : '—',
                sub: summary
                  ? `旧 emo2 冗余 ${summary.legacyEmoRowsInMem.toLocaleString()} 行`
                  : '等待数据',
              },
            ].map((tile) => {
              const Icon = tile.icon;
              return (
                <div
                  key={tile.label}
                  style={{
                    padding: '11px 13px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 4,
                  }}
                >
                  <div style={{ display: 'flex', alignItems: 'center', gap: 6, fontSize: 11.5, color: 'var(--text-muted)' }}>
                    <Icon size={13} color={tile.color} />
                    <span>{tile.label}</span>
                  </div>
                  <div className="mono" style={{ fontSize: 17, fontWeight: 600, fontVariantNumeric: 'tabular-nums' }}>
                    {tile.value}
                  </div>
                  <div className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)', fontVariantNumeric: 'tabular-nums' }}>
                    {tile.sub}
                  </div>
                </div>
              );
            })}
          </div>

          {/* Native Segmented Tab Switcher */}
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
            <div className="segmented" role="tablist" aria-label="数据库管理分区">
              {(
                [
                  { id: 'overview', label: '库表体检' },
                  { id: 'snapshots', label: `在线快照 (${snapshots.length})` },
                  { id: 'cleanup', label: '清理与归档' },
                  { id: 'history', label: `版本历史 (${recentHistory.length})` },
                ] as Array<{ id: DbSubTab; label: string }>
              ).map((item) => (
                <button
                  key={item.id}
                  type="button"
                  role="tab"
                  aria-selected={tab === item.id}
                  className={`segmented-btn ${tab === item.id ? 'active' : ''}`}
                  onClick={() => setTab(item.id)}
                >
                  {item.label}
                </button>
              ))}
            </div>

            {summary && summary.totalReclaimableBytes > 128 * 1024 && (
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                碎片可回收：{formatBytes(summary.totalReclaimableBytes)}
              </span>
            )}
          </div>
        </section>

        {/* Scrollable Content Region (keeps header island fixed & avoids clipping card shadows) */}
        <div
          style={{
            flex: 1,
            minHeight: 0,
            overflowY: 'auto',
            padding: '2px 4px 18px 2px',
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
          }}
        >
        {error && (
          <div
            className="glass-island"
            style={{
              padding: '12px 16px',
              borderColor: 'var(--accent-red-border)',
              background: 'var(--accent-red-bg)',
              color: 'var(--accent-red)',
              fontSize: 12.5,
            }}
          >
            {error}
          </div>
        )}

        {loading && !overview && (
          <div className="glass-island" style={{ padding: 36, textAlign: 'center', color: 'var(--text-muted)', fontSize: 13 }}>
            正在扫描受管数据库与表统计…
          </div>
        )}

        {/* TAB 1: Overview & Table Inspection */}
        {tab === 'overview' && overview && (
          <div key="tab-overview" className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            {lastCheckResult && (
              <section
                className="glass-island"
                style={{
                  padding: '12px 16px',
                  borderColor: lastCheckResult.ok ? 'var(--border-strong)' : 'var(--accent-red-border)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 8,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                  <span style={{ fontSize: 12.5, fontWeight: 600, display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                    <CheckCircle2
                      size={14}
                      color={lastCheckResult.ok ? 'var(--accent-green)' : 'var(--accent-red)'}
                    />
                    最近维护：{lastCheckResult.action}（{lastCheckResult.elapsedMs}ms）
                  </span>
                  <button
                    type="button"
                    className="icon-btn"
                    aria-label="关闭维护结果"
                    onClick={() => setLastCheckResult(null)}
                  >
                    <X size={13} />
                  </button>
                </div>
                <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                  {lastCheckResult.results.map((r) => (
                    <span
                      key={r.id}
                      className="mono"
                      style={{
                        fontSize: 11,
                        padding: '3px 9px',
                        borderRadius: 'var(--radius-pill)',
                        background: r.ok ? 'var(--surface-chip)' : 'var(--accent-red-bg)',
                        border: `1px solid ${r.ok ? 'var(--hairline)' : 'var(--accent-red-border)'}`,
                        color: r.ok ? 'var(--text-secondary)' : 'var(--accent-red)',
                      }}
                    >
                      {r.id}: {r.ok ? 'OK' : r.error || 'ERR'}
                      {r.freedBytes && r.freedBytes > 0 ? ` (-${formatBytes(r.freedBytes)})` : ''}
                    </span>
                  ))}
                </div>
              </section>
            )}

            <section className="glass-island" style={{ padding: '16px 18px', display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ fontSize: 13.5, fontWeight: 600 }}>受管数据库</span>
                <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                  {overview.databases.length} 个
                </span>
              </div>
              <div className="hairline" />

              {overview.databases.map((db) => {
                const open = expandedDbId === db.id;
                const maxTableRows = Math.max(1, ...(db.tables ?? []).map((t) => t.rows));
                return (
                  <div
                    key={db.id}
                    style={{
                      padding: 0,
                      borderRadius: 'var(--radius-control)',
                      background: 'var(--surface-subtle)',
                      border: `1px solid ${open ? 'var(--border-strong)' : 'var(--hairline)'}`,
                      overflow: 'hidden',
                      transition: 'border-color 0.18s ease',
                    }}
                  >
                    <div
                      style={{
                        padding: '11px 14px',
                        display: 'flex',
                        alignItems: 'center',
                        justifyContent: 'space-between',
                        gap: 10,
                        flexWrap: 'wrap',
                      }}
                    >
                      <button
                        type="button"
                        aria-expanded={open}
                        onClick={() => setExpandedDbId(open ? null : db.id)}
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 9,
                          textAlign: 'left',
                          minWidth: 0,
                          flex: '1 1 260px',
                        }}
                      >
                        <ChevronRight
                          size={14}
                          style={{
                            flexShrink: 0,
                            color: 'var(--text-muted)',
                            transform: open ? 'rotate(90deg)' : 'rotate(0deg)',
                            transition: 'transform 0.18s var(--ease-smooth)',
                          }}
                        />
                        <div style={{ minWidth: 0 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 7, flexWrap: 'wrap' }}>
                            <span style={{ fontSize: 13, fontWeight: 600 }}>{db.label}</span>
                            <span
                              style={{
                                fontSize: 10.5,
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
                                background: 'var(--surface-chip)',
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {DB_GROUP_LABELS[db.group] ?? db.group}
                            </span>
                          </div>
                          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                            {db.relPath} · {db.tableCount ?? 0} 表 · {(db.totalRows ?? 0).toLocaleString()} 行
                            {db.journalMode ? ` · ${db.journalMode.toUpperCase()}` : ''}
                          </div>
                        </div>
                      </button>

                      <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                        <div className="mono" style={{ fontSize: 12, textAlign: 'right', fontVariantNumeric: 'tabular-nums', marginRight: 4 }}>
                          <span>{formatBytes(db.sizeBytes)}</span>
                          {(db.walBytes ?? 0) > 0 && (
                            <span style={{ color: 'var(--accent-amber)', marginLeft: 6 }}>
                              +WAL {formatBytes(db.walBytes)}
                            </span>
                          )}
                        </div>
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ fontSize: 11.5, padding: '4px 9px' }}
                          disabled={busyAction !== null}
                          onClick={() => void handleMaintenance('integrity', db.id)}
                        >
                          体检
                        </button>
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ fontSize: 11.5, padding: '4px 9px' }}
                          disabled={busyAction !== null}
                          onClick={() => void handleMaintenance('checkpoint', db.id)}
                        >
                          落盘
                        </button>
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ fontSize: 11.5, padding: '4px 9px' }}
                          disabled={busyAction !== null}
                          onClick={() => void handleMaintenance('vacuum', db.id)}
                        >
                          瘦身
                        </button>
                      </div>
                    </div>

                    <div className="accordion-grid" data-open={open}>
                      <div className="accordion-inner">
                        <div
                          style={{
                            padding: '12px 14px 14px',
                            borderTop: '1px solid var(--hairline)',
                            background: 'var(--surface-subtle)',
                            display: 'grid',
                            gridTemplateColumns: 'repeat(auto-fill, minmax(210px, 1fr))',
                            gap: 8,
                          }}
                        >
                          {(db.tables ?? []).map((t) => {
                            const pct = Math.min(100, Math.round((t.rows / maxTableRows) * 100));
                            return (
                              <div
                                key={t.name}
                                style={{
                                  padding: '7px 10px',
                                  borderRadius: 'var(--radius-sm)',
                                  background: 'var(--surface-input)',
                                  border: '1px solid var(--hairline)',
                                  display: 'flex',
                                  flexDirection: 'column',
                                  gap: 5,
                                }}
                              >
                                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', fontSize: 11.5, gap: 6 }}>
                                  <span
                                    className="mono"
                                    style={{
                                      fontWeight: 500,
                                      overflow: 'hidden',
                                      textOverflow: 'ellipsis',
                                      whiteSpace: 'nowrap',
                                    }}
                                    title={t.name}
                                  >
                                    {t.name}
                                  </span>
                                  <span className="mono" style={{ color: 'var(--text-secondary)', fontVariantNumeric: 'tabular-nums', flexShrink: 0 }}>
                                    {t.rows.toLocaleString()}
                                  </span>
                                </div>
                                <div
                                  style={{
                                    height: 3,
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--surface-track)',
                                    overflow: 'hidden',
                                  }}
                                >
                                  <div
                                    style={{
                                      width: `${pct}%`,
                                      height: '100%',
                                      borderRadius: 'var(--radius-pill)',
                                      background: t.rows > 10000 ? 'var(--accent-amber)' : 'var(--accent-blue)',
                                      transition: 'width 0.3s var(--spring)',
                                    }}
                                  />
                                </div>
                              </div>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })}
            </section>

            {/* Auxiliary Storage Summary */}
            <section className="glass-island" style={{ padding: '14px 18px', display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div style={{ fontSize: 13.5, fontWeight: 600 }}>关联目录与历史残留</div>
              <div className="hairline" />
              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(240px, 1fr))', gap: 10, fontSize: 12 }}>
                <div style={{ padding: '9px 12px', borderRadius: 'var(--radius-sm)', background: 'var(--surface-subtle)', border: '1px solid var(--hairline)' }}>
                  <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>按天日志 ({overview.storage.logs.relPath})</div>
                  <div className="mono" style={{ marginTop: 3, fontWeight: 600 }}>
                    {overview.storage.logs.fileCount} 个文件 · {formatBytes(overview.storage.logs.bytes)}
                  </div>
                  {overview.storage.logs.oldestDate && (
                    <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                      {overview.storage.logs.oldestDate} ~ {overview.storage.logs.newestDate}
                    </div>
                  )}
                </div>

                <div style={{ padding: '9px 12px', borderRadius: 'var(--radius-sm)', background: 'var(--surface-subtle)', border: '1px solid var(--hairline)' }}>
                  <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>可读导出 ({overview.storage.exports.relPath})</div>
                  <div className="mono" style={{ marginTop: 3, fontWeight: 600 }}>
                    {overview.storage.exports.fileCount.toLocaleString()} 个文件 · {formatBytes(overview.storage.exports.bytes)}
                  </div>
                </div>

                <div style={{ padding: '9px 12px', borderRadius: 'var(--radius-sm)', background: 'var(--surface-subtle)', border: '1px solid var(--hairline)' }}>
                  <div style={{ color: 'var(--text-muted)', fontSize: 11 }}>历史残留</div>
                  <div className="mono" style={{ marginTop: 3, fontWeight: 600 }}>
                    {overview.storage.legacyResiduals.length} 项 · {formatBytes(overview.summary.residualsBytes)}
                  </div>
                </div>
              </div>
            </section>
          </div>
        )}

        {/* TAB 2: Online Snapshots & Safe Restore */}
        {tab === 'snapshots' && (
          <div key="tab-snapshots" className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <section className="glass-island" style={{ padding: '16px 20px', display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
                <div style={{ fontSize: 13.5, fontWeight: 600 }}>新建快照</div>
                <div className="segmented" role="radiogroup" aria-label="快照范围">
                  <button
                    type="button"
                    role="radio"
                    aria-checked={snapScope === 'core'}
                    className={`segmented-btn ${snapScope === 'core' ? 'active' : ''}`}
                    onClick={() => setSnapScope('core')}
                  >
                    核心库
                  </button>
                  <button
                    type="button"
                    role="radio"
                    aria-checked={snapScope === 'all'}
                    className={`segmented-btn ${snapScope === 'all' ? 'active' : ''}`}
                    onClick={() => setSnapScope('all')}
                  >
                    全量（含情绪库）
                  </button>
                </div>
              </div>

              <div className="hairline" />

              <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                <input
                  type="text"
                  placeholder="备注（可选）"
                  value={snapLabel}
                  onChange={(e) => setSnapLabel(e.target.value)}
                  style={{
                    flex: '1 1 240px',
                    padding: '7px 11px',
                    borderRadius: 'var(--radius-sm)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                    fontSize: 12.5,
                  }}
                />
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontSize: 12, color: 'var(--text-secondary)' }}>
                  <span>最多保留</span>
                  <NumericInput value={snapMaxKeep} onChange={setSnapMaxKeep} width={56} ariaLabel="快照最多保留份数" />
                  <span>份</span>
                </div>
                <button
                  type="button"
                  className="primary-btn"
                  disabled={busyAction !== null}
                  onClick={() => void handleCreateSnapshot()}
                >
                  <Archive size={13} />
                  {busyAction === 'snap:create' ? '热备中…' : '立即创建快照'}
                </button>
              </div>
            </section>

            <section className="glass-island" style={{ padding: '16px 18px', display: 'flex', flexDirection: 'column', gap: 10 }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                <span style={{ fontSize: 13.5, fontWeight: 600 }}>快照列表</span>
                <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{snapshots.length} 份</span>
              </div>
              <div className="hairline" />

              {snapshots.length === 0 ? (
                <div style={{ padding: 24, textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5 }}>
                  暂无快照
                </div>
              ) : (
                snapshots.map((snap) => {
                  const isArmed = armedDeleteSnapId === snap.id;
                  return (
                    <div
                      key={snap.id}
                      className="glass-card-hover"
                      style={{
                        padding: '12px 14px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
                        border: '1px solid var(--hairline)',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                      }}
                    >
                      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
                        <div style={{ minWidth: 0 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
                            <span className="mono" style={{ fontSize: 12.5, fontWeight: 600 }}>{snap.id}</span>
                            {snap.label && (
                              <span style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>{snap.label}</span>
                            )}
                          </div>
                          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                            {formatTs(snap.createdAt)} · {snap.scope === 'all' ? '全量库' : '核心库'} · {snap.files.length} 个库 · {formatBytes(snap.totalBytes)}
                          </div>
                        </div>

                        <div style={{ display: 'flex', gap: 6 }}>
                          <button
                            type="button"
                            className="ghost-btn"
                            style={{ fontSize: 12, padding: '5px 10px' }}
                            disabled={busyAction !== null}
                            onClick={() => setConfirmRestoreSnap(snap)}
                          >
                            <RotateCcw size={12} />
                            安全恢复
                          </button>
                          <button
                            type="button"
                            className="ghost-btn danger"
                            style={{
                              fontSize: 12,
                              padding: '5px 10px',
                              borderColor: isArmed ? 'var(--accent-red-border)' : undefined,
                              color: isArmed ? 'var(--accent-red)' : undefined,
                            }}
                            disabled={busyAction !== null}
                            onClick={() => handleArmOrDeleteSnapshot(snap.id)}
                          >
                            <Trash2 size={12} />
                            {isArmed ? '再点确认删除' : '删除'}
                          </button>
                        </div>
                      </div>

                      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                        {snap.files.map((f) => (
                          <span
                            key={f.dbId}
                            className="mono"
                            title={`SHA-256: ${f.sha256}`}
                            style={{
                              fontSize: 10.5,
                              padding: '2px 8px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'var(--surface-chip)',
                              color: 'var(--text-secondary)',
                            }}
                          >
                            {f.dbId} · {formatBytes(f.bytes)}
                          </span>
                        ))}
                      </div>
                    </div>
                  );
                })
              )}
            </section>
          </div>
        )}

        {/* TAB 3: Table & Log Cleanup (Settings-style Native Toggles + Accordions) */}
        {tab === 'cleanup' && (
          <div key="tab-cleanup" className="enter-swap" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
            <section className="glass-island" style={{ padding: '16px 20px', display: 'flex', flexDirection: 'column', gap: 14 }}>
              <div style={{ fontSize: 13.5, fontWeight: 600 }}>清理策略</div>
              <div className="hairline" />

              {/* Row 1: tool_calls */}
              <div>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                  <span id="uc-db-clean-tc" style={{ fontSize: 13, fontWeight: 500 }}>工具调用明细 (tool_calls)</span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={cleanToolCalls}
                    aria-labelledby="uc-db-clean-tc"
                    data-checked={cleanToolCalls}
                    onClick={() => { setCleanToolCalls((v) => !v); setCleanupPreview(null); }}
                  />
                </div>
                <div className="accordion-grid" data-open={cleanToolCalls}>
                  <div className="accordion-inner">
                    <div
                      style={{
                        marginTop: 10,
                        paddingLeft: 14,
                        borderLeft: '1px solid var(--hairline)',
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        flexWrap: 'wrap',
                        fontSize: 12,
                        color: 'var(--text-secondary)',
                      }}
                    >
                      <span>保留</span>
                      <NumericInput value={toolCallsDays} onChange={(v) => { setToolCallsDays(v); setCleanupPreview(null); }} width={62} ariaLabel="tool_calls 保留天数" />
                      <span>天 / 上限</span>
                      <NumericInput value={toolCallsMaxRows} onChange={(v) => { setToolCallsMaxRows(v); setCleanupPreview(null); }} width={82} ariaLabel="tool_calls 最多保留行数" />
                      <span>行</span>
                    </div>
                  </div>
                </div>
              </div>

              {/* Row 2: events */}
              <div>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                  <span id="uc-db-clean-ev" style={{ fontSize: 13, fontWeight: 500 }}>系统事件流水 (events)</span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={cleanEvents}
                    aria-labelledby="uc-db-clean-ev"
                    data-checked={cleanEvents}
                    onClick={() => { setCleanEvents((v) => !v); setCleanupPreview(null); }}
                  />
                </div>
                <div className="accordion-grid" data-open={cleanEvents}>
                  <div className="accordion-inner">
                    <div
                      style={{
                        marginTop: 10,
                        paddingLeft: 14,
                        borderLeft: '1px solid var(--hairline)',
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        fontSize: 12,
                        color: 'var(--text-secondary)',
                      }}
                    >
                      <span>保留</span>
                      <NumericInput value={eventsDays} onChange={(v) => { setEventsDays(v); setCleanupPreview(null); }} width={62} ariaLabel="events 保留天数" />
                      <span>天</span>
                    </div>
                  </div>
                </div>
              </div>

              {/* Row 3: audit */}
              <div>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                  <span id="uc-db-clean-aud" style={{ fontSize: 13, fontWeight: 500 }}>审计记录 (audit)</span>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={cleanAudit}
                    aria-labelledby="uc-db-clean-aud"
                    data-checked={cleanAudit}
                    onClick={() => { setCleanAudit((v) => !v); setCleanupPreview(null); }}
                  />
                </div>
                <div className="accordion-grid" data-open={cleanAudit}>
                  <div className="accordion-inner">
                    <div
                      style={{
                        marginTop: 10,
                        paddingLeft: 14,
                        borderLeft: '1px solid var(--hairline)',
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        fontSize: 12,
                        color: 'var(--text-secondary)',
                      }}
                    >
                      <span>保留</span>
                      <NumericInput value={auditDays} onChange={(v) => { setAuditDays(v); setCleanupPreview(null); }} width={62} ariaLabel="audit 保留天数" />
                      <span>天</span>
                    </div>
                  </div>
                </div>
              </div>

              {/* Row 4: legacy emo2 in mem.db */}
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <span id="uc-db-clean-emo" style={{ fontSize: 13, fontWeight: 500 }}>旧版情绪表 (emo2_*)</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {summary?.legacyEmoRowsInMem.toLocaleString() ?? 0} 行
                  </span>
                </div>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={cleanLegacyEmo}
                  aria-labelledby="uc-db-clean-emo"
                  data-checked={cleanLegacyEmo}
                  onClick={() => { setCleanLegacyEmo((v) => !v); setCleanupPreview(null); }}
                />
              </div>

              {/* Row 5: logs/*.jsonl */}
              <div>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                  <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                    <span id="uc-db-clean-logs" style={{ fontSize: 13, fontWeight: 500 }}>按天日志 (日志/*.jsonl)</span>
                    <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                      {summary?.logsFiles ?? 0} 份 · {formatBytes(summary?.logsBytes)}
                    </span>
                  </div>
                  <button
                    type="button"
                    className="toggle-switch"
                    role="switch"
                    aria-checked={cleanLogs}
                    aria-labelledby="uc-db-clean-logs"
                    data-checked={cleanLogs}
                    onClick={() => { setCleanLogs((v) => !v); setCleanupPreview(null); }}
                  />
                </div>
                <div className="accordion-grid" data-open={cleanLogs}>
                  <div className="accordion-inner">
                    <div
                      style={{
                        marginTop: 10,
                        paddingLeft: 14,
                        borderLeft: '1px solid var(--hairline)',
                        display: 'flex',
                        alignItems: 'center',
                        gap: 10,
                        fontSize: 12,
                        color: 'var(--text-secondary)',
                      }}
                    >
                      <span>保留</span>
                      <NumericInput value={logsDays} onChange={(v) => { setLogsDays(v); setCleanupPreview(null); }} width={62} ariaLabel="日志保留天数" />
                      <span>天</span>
                    </div>
                  </div>
                </div>
              </div>

              {/* Row 6: legacy residuals */}
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <span id="uc-db-clean-res" style={{ fontSize: 13, fontWeight: 500 }}>历史旧库残留</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {summary?.residualsCount ?? 0} 项 · {formatBytes(summary?.residualsBytes)}
                  </span>
                </div>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={cleanResiduals}
                  aria-labelledby="uc-db-clean-res"
                  data-checked={cleanResiduals}
                  onClick={() => { setCleanResiduals((v) => !v); setCleanupPreview(null); }}
                />
              </div>

              <div className="hairline" />

              {/* Safety options */}
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <span id="uc-db-snap-before" style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  清理前自动快照
                </span>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={snapshotBeforeClean}
                  aria-labelledby="uc-db-snap-before"
                  data-checked={snapshotBeforeClean}
                  onClick={() => setSnapshotBeforeClean((v) => !v)}
                />
              </div>

              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
                <span id="uc-db-vac-after" style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>
                  清理后自动 VACUUM
                </span>
                <button
                  type="button"
                  className="toggle-switch"
                  role="switch"
                  aria-checked={vacuumAfterClean}
                  aria-labelledby="uc-db-vac-after"
                  data-checked={vacuumAfterClean}
                  onClick={() => setVacuumAfterClean((v) => !v)}
                />
              </div>

              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 8, marginTop: 4 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  disabled={busyAction !== null}
                  onClick={() => void handleCleanupPreview()}
                >
                  {busyAction === 'cleanup:dry' ? '试算中…' : '试算预估'}
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  disabled={!cleanupPreview || busyAction !== null}
                  onClick={() => void handleCleanupExecute()}
                >
                  {busyAction === 'cleanup:exec' ? '清理中…' : '确认执行清理'}
                </button>
              </div>
            </section>

            {cleanupPreview && (
              <section
                className="glass-island enter-pop"
                style={{
                  padding: '14px 18px',
                  borderColor: 'var(--border-strong)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 8,
                }}
              >
                <div style={{ fontSize: 13, fontWeight: 600 }}>
                  试算结果：预计删除 {(cleanupPreview.estimatedRows ?? 0).toLocaleString()} 行记录，释放旧文件{' '}
                  {formatBytes(cleanupPreview.estimatedFileBytes)}
                </div>
                <div className="hairline" />
                {cleanupPreview.items.map((it) => (
                  <div
                    key={it.key}
                    className="mono"
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      fontSize: 12,
                      color: 'var(--text-secondary)',
                      fontVariantNumeric: 'tabular-nums',
                    }}
                  >
                    <span>{it.label}</span>
                    <span>
                      {it.rows !== undefined ? `${it.rows.toLocaleString()} 行` : ''}
                      {it.files !== undefined ? `${it.files} 项 · ${formatBytes(it.bytes)}` : ''}
                    </span>
                  </div>
                ))}
              </section>
            )}
          </div>
        )}

        {/* TAB 4: Static Memory & Item Version History */}
        {tab === 'history' && (
          <section key="tab-history" className="glass-island enter-swap" style={{ padding: '16px 18px', display: 'flex', flexDirection: 'column', gap: 12 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 10, flexWrap: 'wrap' }}>
              <div className="segmented" role="tablist" aria-label="变更类型筛选">
                {[
                  { val: '', label: '全部变更' },
                  { val: 'static-merge', label: '静态合并' },
                  { val: 'edit', label: '内容编辑' },
                  { val: 'restore', label: '历史回滚' },
                ].map((opt) => (
                  <button
                    key={opt.val || 'all'}
                    type="button"
                    role="tab"
                    aria-selected={historyFilter === opt.val}
                    className={`segmented-btn ${historyFilter === opt.val ? 'active' : ''}`}
                    onClick={() => {
                      setHistoryFilter(opt.val);
                      void loadAll({ silent: true, actionFilter: opt.val });
                    }}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
              <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                {recentHistory.length} 条
              </span>
            </div>

            <div className="hairline" />

            {recentHistory.length === 0 ? (
              <div style={{ padding: 24, textAlign: 'center', color: 'var(--text-muted)', fontSize: 12.5 }}>
                暂无历史快照
              </div>
            ) : (
              recentHistory.map((h) => {
                const open = expandedHistoryId === h.historyId;
                const isStaticMerge = h.action === 'static-merge';
                const reviveChecked = restoreSourcesMap[h.historyId] ?? true;
                return (
                  <div
                    key={h.historyId}
                    style={{
                      padding: 0,
                      borderRadius: 'var(--radius-control)',
                      background: 'var(--surface-subtle)',
                      border: `1px solid ${open ? 'var(--border-strong)' : 'var(--hairline)'}`,
                      overflow: 'hidden',
                      transition: 'border-color 0.18s ease',
                    }}
                  >
                    <div
                      style={{
                        padding: '11px 14px',
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 10,
                        flexWrap: 'wrap',
                      }}
                    >
                      <button
                        type="button"
                        aria-expanded={open}
                        onClick={() => setExpandedHistoryId(open ? null : h.historyId)}
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 9,
                          textAlign: 'left',
                          minWidth: 0,
                          flex: '1 1 260px',
                        }}
                      >
                        <ChevronRight
                          size={14}
                          style={{
                            flexShrink: 0,
                            color: 'var(--text-muted)',
                            transform: open ? 'rotate(90deg)' : 'rotate(0deg)',
                            transition: 'transform 0.18s var(--ease-smooth)',
                          }}
                        />
                        <div style={{ minWidth: 0 }}>
                          <div style={{ display: 'flex', alignItems: 'center', gap: 7, flexWrap: 'wrap' }}>
                            <span style={{ fontSize: 13, fontWeight: 600 }}>
                              #{h.itemId} {h.title}
                            </span>
                            <span
                              className="mono"
                              style={{
                                fontSize: 10.5,
                                padding: '1px 7px',
                                borderRadius: 'var(--radius-pill)',
                                background: 'var(--surface-chip)',
                                color: 'var(--text-secondary)',
                              }}
                            >
                              {ACTION_LABELS[h.action] ?? h.action} · 旧 v{h.version}
                              {h.currentVersion ? ` → 现 v${h.currentVersion}` : ''}
                            </span>
                          </div>
                          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)', marginTop: 2 }}>
                            {formatTs(h.archivedAt)} · {h.actor || 'system'} · {h.category}
                            {h.reason ? ` · ${h.reason}` : ''}
                          </div>
                        </div>
                      </button>

                      <div style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
                        {isStaticMerge && h.relatedIds.length > 0 && (
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 7, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                            <span>恢复 {h.relatedIds.length} 条源记忆</span>
                            <button
                              type="button"
                              className="toggle-switch"
                              role="switch"
                              aria-checked={reviveChecked}
                              aria-label="同时恢复被并入的源记忆"
                              data-checked={reviveChecked}
                              onClick={() =>
                                setRestoreSourcesMap((prev) => ({
                                  ...prev,
                                  [h.historyId]: !reviveChecked,
                                }))
                              }
                            />
                          </div>
                        )}
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ fontSize: 12, padding: '5px 10px' }}
                          disabled={busyAction !== null}
                          onClick={() => void handleRestoreHistoryItem(h)}
                        >
                          <RotateCcw size={12} />
                          回滚到此版
                        </button>
                      </div>
                    </div>

                    <div className="accordion-grid" data-open={open}>
                      <div className="accordion-inner">
                        <div
                          style={{
                            padding: '10px 14px 12px',
                            borderTop: '1px solid var(--hairline)',
                            background: 'var(--surface-subtle)',
                            display: 'flex',
                            flexDirection: 'column',
                            gap: 8,
                          }}
                        >
                          {h.relatedIds.length > 0 && (
                            <div className="mono" style={{ fontSize: 11, color: 'var(--text-secondary)' }}>
                              关联条目：{h.relatedIds.map((r) => `#${r.id}${r.version ? `v${r.version}` : ''}${r.title ? ` (${r.title})` : ''}`).join('，')}
                            </div>
                          )}
                          {h.summary && (
                            <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
                              <strong>旧摘要：</strong>
                              {h.summary}
                            </div>
                          )}
                          <pre
                            className="bubble-selectable mono"
                            style={{
                              margin: 0,
                              padding: 12,
                              borderRadius: 'var(--radius-sm)',
                              background: 'var(--bg-terminal)',
                              border: '1px solid var(--hairline)',
                              fontSize: 12,
                              lineHeight: 1.65,
                              whiteSpace: 'pre-wrap',
                              maxHeight: 260,
                              overflowY: 'auto',
                            }}
                          >
                            {h.body || '(空正文)'}
                          </pre>
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })
            )}
          </section>
        )}
        </div>
      </div>
    </main>

      {/* Confirm Snapshot Restore Modal (outside transformed main so fixed covers full viewport) */}
      {restoreModalPresence.present && restoreModalPresence.value && (
        <div
          className="backdrop-in"
          data-closing={restoreModalPresence.closing || undefined}
          role="dialog"
          aria-modal="true"
          aria-label="确认在线恢复快照"
          onClick={(e) => {
            if (e.target === e.currentTarget && !busyAction) setConfirmRestoreSnap(null);
          }}
          style={{
            position: 'fixed',
            inset: 0,
            background: 'var(--backdrop-scrim)',
            backdropFilter: 'blur(6px)',
            zIndex: 'var(--z-modal)',
            display: 'grid',
            placeItems: 'center',
            pointerEvents: 'auto',
            padding: 24,
          }}
        >
          <div
            className="glass-island-strong modal-spring"
            data-closing={restoreModalPresence.closing || undefined}
            onClick={(e) => e.stopPropagation()}
            style={{ width: 'min(480px, 92vw)', padding: '20px 22px', display: 'flex', flexDirection: 'column', gap: 12 }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12 }}>
              <h3 style={{ margin: 0, fontSize: 15.5, fontWeight: 600 }}>确认从快照在线恢复？</h3>
              <button
                type="button"
                className="icon-btn"
                aria-label="关闭弹窗"
                disabled={busyAction !== null}
                onClick={() => setConfirmRestoreSnap(null)}
              >
                <X size={15} />
              </button>
            </div>
            <div className="hairline" />
            <div style={{ fontSize: 13, lineHeight: 1.65, color: 'var(--text-secondary)' }}>
              从 <span className="mono" style={{ color: 'var(--text-primary)' }}>{restoreModalPresence.value.id}</span>（{restoreModalPresence.value.files.length} 库 · {formatBytes(restoreModalPresence.value.totalBytes)}）在线恢复，覆盖前将自动留存 <span className="mono" style={{ color: 'var(--text-primary)' }}>pre-restore</span> 备份。
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, marginTop: 4 }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={busyAction !== null}
                onClick={() => setConfirmRestoreSnap(null)}
              >
                取消
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={busyAction !== null}
                onClick={() => void handleConfirmRestoreSnapshot()}
              >
                {busyAction ? '恢复中…' : '确认在线恢复'}
              </button>
            </div>
          </div>
        </div>
      )}
    </>
  );
}
