import { ChevronDown, Clock, X } from 'lucide-react';
import { saveMemoryLifecycleConfig, triggerMemoryMaintTask } from '../../api/client';
import type { MemoryRuntimeMetrics, UnifiedRecallStatus } from '../../api/types';
import { type MaintTask, MAINT_KIND_LABELS, MAINT_STATE_LABELS, formatMaintTime } from './memoryHelpers';
import { type Dispatch, type SetStateAction } from 'react';

interface MemoryMaintenancePaneProps {
  maintPresence: { present: boolean; value: true | null; closing: boolean; };
  setMaintOpen: Dispatch<SetStateAction<boolean>>;
  onNotify: (msg: string) => void;
  reloadMaintTasks: () => Promise<void>;
  sinkDraft: number;
  setSinkDraft: Dispatch<SetStateAction<number>>;
  needText: string;
  needInvalid: boolean;
  setNeedText: Dispatch<SetStateAction<string>>;
  savingCfg: boolean;
  setSavingCfg: Dispatch<SetStateAction<boolean>>;
  needParsed: number;
  onUpdateRuntimeMetrics: (next: MemoryRuntimeMetrics) => void;
  runtimeMetrics: MemoryRuntimeMetrics;
  recallCfgOpen: boolean;
  setRecallCfgOpen: Dispatch<SetStateAction<boolean>>;
  recallStatus: UnifiedRecallStatus | null;
  maintLoading: boolean;
  maintTasks: MaintTask[];
  maintError: string | null;
}

export function MemoryMaintenancePane({
  maintPresence,
  setMaintOpen,
  onNotify,
  reloadMaintTasks,
  sinkDraft,
  setSinkDraft,
  needText,
  needInvalid,
  setNeedText,
  savingCfg,
  setSavingCfg,
  needParsed,
  onUpdateRuntimeMetrics,
  runtimeMetrics,
  recallCfgOpen,
  setRecallCfgOpen,
  recallStatus,
  maintLoading,
  maintTasks,
  maintError,
}: MemoryMaintenancePaneProps) {
  return (
        <div
          id="uc-maint-panel"
          className="glass-island-strong enter-top-center"
          data-closing={maintPresence.closing || undefined}
          style={{
            position: 'fixed',
            top: 96,
            left: '50%',
            transform: 'translateX(-50%)',
            width: 348,
            maxHeight: 'calc(100vh - 116px)',
            overflow: 'hidden',
            padding: 14,
            zIndex: 'var(--z-panel)',
            pointerEvents: 'auto',
            display: 'flex',
            flexDirection: 'column',
            gap: 10,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12.5, fontWeight: 600, flexShrink: 0 }}>
            <span>记忆维护任务（提炼 / 消化 / 做梦）</span>
            <button type="button" className="icon-btn" aria-label="关闭维护面板" style={{ width: 22, height: 22 }} onClick={() => setMaintOpen(false)}>
              <X size={13} />
            </button>
          </div>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('digest');
                onNotify(r.ok ? '已创建竞争档消化任务' : `创建失败：${r.error || '记忆库离线'}`);
                // 不论成败都重拉一次：失败时也要让面板显示的是后端真实状态。
                await reloadMaintTasks();
              }}
            >
              触发消化
            </button>
            <button
              className="ghost-btn"
              style={{ flex: 1, justifyContent: 'center', fontSize: 12 }}
              onClick={async () => {
                const r = await triggerMemoryMaintTask('dream');
                onNotify(r.ok ? '已创建静态层做梦任务' : `创建失败：${r.error || '记忆库离线'}`);
                await reloadMaintTasks();
              }}
            >
              触发做梦
            </button>
          </div>
          <div className="hairline" />

          {/* Configurable Sink Threshold & Digest Trigger Count */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12 }}>
              <span style={{ color: 'var(--text-secondary)' }}>沉降红线阈值</span>
              <span className="mono" style={{ color: 'var(--accent-red)', fontWeight: 600 }}>{sinkDraft}%</span>
            </div>
            <input
              type="range"
              min={5}
              max={80}
              step={1}
              value={sinkDraft}
              aria-label="沉降红线阈值"
              aria-valuetext={`${sinkDraft}%`}
              onChange={(e) => setSinkDraft(Number(e.target.value))}
              style={{ width: '100%', accentColor: '#f87171', cursor: 'pointer' }}
            />
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 12, gap: 10 }}>
              <span style={{ color: 'var(--text-secondary)' }}>触发提炼整理条数</span>
              <div style={{ display: 'flex', alignItems: 'center', gap: 6 }}>
                {/* ⚠️ 2026-12-09 修：改成存文本草稿，保存时才解析校验。
                    原先 onChange 里 `Number(v) || 100` 会在清空输入框的瞬间把它顶回 100，
                    用户根本没法删掉重打（删一个字符就弹回 100）。 */}
                <input
                  type="number"
                  min={10}
                  max={500}
                  value={needText}
                  aria-label="触发提炼整理条数"
                  aria-invalid={needInvalid}
                  aria-describedby="uc-need-hint"
                  onChange={(e) => setNeedText(e.target.value)}
                  className="mono"
                  style={{
                    width: 66,
                    padding: '4px 8px',
                    borderRadius: 8,
                    background: 'var(--surface-input)',
                    border: `1px solid ${needInvalid ? 'var(--accent-red)' : 'var(--border-glass)'}`,
                    color: 'var(--text-primary)',
                    fontSize: 12,
                    textAlign: 'right',
                  }}
                />
                <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>条</span>
              </div>
            </div>
            {needInvalid && (
              <span id="uc-need-hint" style={{ fontSize: 10.5, color: 'var(--accent-red)' }}>
                请输入 10–500 之间的整数
              </span>
            )}
            <button
              className="primary-btn"
              style={{ marginTop: 2, padding: '6px 12px', fontSize: 12, width: '100%' }}
              disabled={needInvalid || savingCfg}
              onClick={async () => {
                if (needInvalid || savingCfg) return;
                setSavingCfg(true);
                const res = await saveMemoryLifecycleConfig(sinkDraft, needParsed);
                setSavingCfg(false);
                // ⚠️ 2026-12-09 修：保存成功后把后端实际落的值写回草稿，
                // 否则后端 clamp 后的值跟界面显示的会不一致（存的是 8、后端夹成 10）。
                setSinkDraft(res.sinkPct);
                setNeedText(String(res.refineNoteCount));
                onUpdateRuntimeMetrics({
                  ...runtimeMetrics,
                  sinkPct: res.sinkPct,
                  refineNoteCount: res.refineNoteCount,
                });
                onNotify(
                  res.persistedToBackend
                    ? `已保存：沉降红线 ${res.sinkPct}% · 触发整理 ${res.refineNoteCount} 条`
                    : `⚠️ 仅本地生效：红线 ${res.sinkPct}% · 触发 ${res.refineNoteCount} 条（后端未持久化，重启后会丢）`,
                );
              }}
            >
              {savingCfg ? '保存中…' : '保存沉降与整理配置'}
            </button>
          </div>
          <div className="hairline" />
          {/* 统一召回配置（只读摘要） */}
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <button
              type="button"
              aria-expanded={recallCfgOpen}
              onClick={() => setRecallCfgOpen((v) => !v)}
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                width: '100%',
                padding: '2px 0',
                fontSize: 12,
                color: 'var(--text-secondary)',
                background: 'transparent',
                cursor: 'pointer',
              }}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                <span>统一召回</span>
                <span
                  className="mono"
                  style={{
                    fontSize: 11,
                    color:
                      recallStatus && (recallStatus.activeSessions > 0 || recallStatus.config.enabled)
                        ? 'var(--accent-green)'
                        : 'var(--text-muted)',
                  }}
                >
                  {recallStatus
                    ? recallStatus.activeSessions > 0
                      ? `运行中 · ${recallStatus.activeSessions} 会话`
                      : recallStatus.config.enabled
                        ? '全局已开'
                        : '按成员控制'
                    : '离线'}
                </span>
              </span>
              <ChevronDown
                size={12}
                style={{
                  transform: recallCfgOpen ? 'rotate(180deg)' : 'rotate(0deg)',
                  transition: 'transform 0.24s var(--spring)',
                }}
              />
            </button>
            <div className="accordion-grid" data-open={recallCfgOpen}>
              <div className="accordion-inner">
                <div
                  style={{
                    padding: '8px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-subtle)',
                    border: '1px solid var(--hairline)',
                    display: 'grid',
                    gridTemplateColumns: '1fr auto',
                    gap: '4px 10px',
                    fontSize: 11,
                  }}
                >
                  {recallStatus ? (
                    <>
                      <span style={{ color: 'var(--text-muted)' }}>活跃会话</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.activeSessions}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>长粘贴跳过</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.maxPasteChars} 字
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>会话状态 TTL</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {Math.round(recallStatus.config.sessionStateTtlSec / 60)} 分钟
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>专词稀缺比例</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.ultraRareDfRatio}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>工作 / 情景配额</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.workQuota} / {recallStatus.config.episodicQuota}
                      </span>
                      <span style={{ color: 'var(--text-muted)' }}>情景硬阈值</span>
                      <span className="mono" style={{ color: 'var(--text-primary)', fontVariantNumeric: 'tabular-nums', textAlign: 'right' }}>
                        {recallStatus.config.tauEpisodic}
                      </span>
                    </>
                  ) : (
                    <span style={{ color: 'var(--text-muted)', gridColumn: '1 / -1' }}>离线</span>
                  )}
                </div>
              </div>
            </div>
          </div>
          <div className="hairline" />
          {/* 真实维护任务：数据源 GET /tasks（后端 tasks::list_tasks）。加载/空/错误三态都要说清楚。 */}
          <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', fontSize: 11.5, flexShrink: 0 }}>
            <span style={{ color: 'var(--text-secondary)' }}>维护任务</span>
            <button
              className="ghost-btn"
              style={{ padding: '1px 8px', fontSize: 10.5 }}
              onClick={() => void reloadMaintTasks()}
              disabled={maintLoading}
            >
              {maintLoading ? '刷新中…' : '刷新'}
            </button>
          </div>
          <div
            style={{
              flex: 1,
              minHeight: 0,
              overflowY: 'auto',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
              paddingRight: 2,
            }}
          >
            {maintLoading && maintTasks.length === 0 && (
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 2px' }}>正在读取维护任务…</div>
            )}
            {!maintLoading && maintError && (
              <div style={{ fontSize: 11.5, color: 'var(--accent-red)', padding: '6px 2px', lineHeight: 1.5 }}>
                维护任务读取失败：{maintError}
                {maintTasks.length > 0 && <div style={{ color: 'var(--text-muted)' }}>下面是上次成功读到的记录。</div>}
              </div>
            )}
            {!maintError && !maintLoading && maintTasks.length === 0 && (
              <div style={{ fontSize: 11.5, color: 'var(--text-muted)', padding: '6px 2px', lineHeight: 1.5 }}>
                暂无维护任务。点上面的「触发消化」或「触发做梦」后，这里会显示后端真实排队的任务。
              </div>
            )}
            {maintTasks.map((t) => (
              <div
                key={t.id}
                style={{
                  padding: '8px 10px',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--surface-subtle)',
                  border: '1px solid var(--hairline)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 4,
                  flexShrink: 0,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 12 }}>
                  <span>{MAINT_KIND_LABELS[t.kind] ?? t.kind}</span>
                  <span
                    className="mono"
                    style={{ fontSize: 11, color: 'var(--text-muted)', display: 'inline-flex', alignItems: 'center', gap: 4 }}
                  >
                    <Clock size={10} />
                    {formatMaintTime(t.createdAt)}
                  </span>
                </div>
                <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                  {MAINT_STATE_LABELS[t.state] ?? t.state}
                  {t.total > 0 ? ` · ${t.total} 条候选` : ''}
                  {t.error ? ` · ${t.error}` : ''}
                </div>
                <div className="mono" style={{ fontSize: 10, color: 'var(--text-muted)' }}>{t.id}</div>
              </div>
            ))}
          </div>
        </div>
      );
}
