import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useExitClose } from '../hooks/usePresence';
import {
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronDown,
  ChevronUp,
  Copy,
  FolderOpen,
  RefreshCw,
  X,
} from 'lucide-react';
import { getQuickStartStatus, openModelsDir, type QuickStartStatus } from '../api/client';
import { UcLogoMark } from './UcSplashAndDots';

interface QuickStartModalProps {
  open: boolean;
  /** true 表示处于首次启动由 UC 双线拉开的流程中；false 表示从设置页打开 */
  fromSplash?: boolean;
  revealRef?: RefObject<HTMLDivElement | null>;
  onClose: () => void;
  onNotify: (msg: string) => void;
}

type StepId = 0 | 1 | 2;

export function QuickStartModal({
  open,
  fromSplash = false,
  revealRef,
  onClose,
  onNotify,
}: QuickStartModalProps) {
  const [step, setStep] = useState<StepId>(0);
  const [direction, setDirection] = useState<1 | -1>(1);
  const [status, setStatus] = useState<QuickStartStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [checkedSteps, setCheckedSteps] = useState<Record<number, boolean>>({});
  const [nudgeKey, setNudgeKey] = useState(0);
  const [unlockKey, setUnlockKey] = useState(0);
  const [copiedStep, setCopiedStep] = useState<number | null>(null);
  const [showManualJson, setShowManualJson] = useState(false);
  const prevDoneRef = useRef(false);
  const { closing, requestClose } = useExitClose(onClose, 170);

  async function refresh(markChecked = false) {
    setChecking(true);
    try {
      const res = await getQuickStartStatus();
      if (res) setStatus(res);
      if (markChecked) {
        setCheckedSteps((prev) => ({ ...prev, [step]: true }));
        const nowDone =
          step === 0
            ? Boolean(res?.modelReady && res?.onnxRuntimePath)
            : step === 1
              ? Boolean(res?.mcpBinExists && res?.hostConnected)
              : Boolean(res?.douyinCliFound);
        if (nowDone) {
          setUnlockKey((k) => k + 1);
          onNotify('检测通过');
        } else {
          setNudgeKey((k) => k + 1);
        }
      }
    } finally {
      setChecking(false);
    }
  }

  useEffect(() => {
    if (open) {
      setStep(0);
      setDirection(1);
      setCheckedSteps({});
      setCopiedStep(null);
      setShowManualJson(false);
      prevDoneRef.current = false;
      void refresh(false);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  // 后端没返回时的文字回退。数据跟着程序目录走（2026-12-12 用户定），
  // 不再指向 %LOCALAPPDATA%。正常情况 status.modelsDir 一定有值，这里只是兜底。
  const modelsDir = status?.modelsDir || '<UC 安装目录>\\local\\models';
  const mcpBinPath = status?.mcpBinPath || 'console-mcp.exe';
  const controlPort = status?.controlPort ?? 19395;

  const step1Done = Boolean(status?.modelReady && status?.onnxRuntimePath);
  const step2Done = Boolean(status?.mcpBinExists && status?.hostConnected);
  const step3Done = Boolean(status?.douyinCliFound);

  const currentDone =
    step === 0 ? step1Done : step === 1 ? step2Done : step3Done;

  useEffect(() => {
    if (currentDone && !prevDoneRef.current) {
      setUnlockKey((k) => k + 1);
    }
    prevDoneRef.current = currentDone;
  }, [currentDone]);

  const prompts = useMemo(() => {
    const p1 = [
      '请帮我为统一控制台（Unified Console）安装「记忆库语义向量模型和推理引擎」，用来把记忆文本转成向量：',
      '',
      '【是什么 & 去哪里拿】',
      '1. 中文向量模型 bge-small-zh-v1.5（ONNX 量化版，约 23 MB）：',
      '   - 官方文件页：https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main',
      '   - 需下载两个文件：tokenizer.json 与 onnx/model_quantized.onnx',
      '2. 推理引擎动态库 onnxruntime.dll（Windows x64，需匹配 api-23 / 1.23+ 版本）：',
      '   - 官方发布页：https://github.com/microsoft/onnxruntime/releases',
      '   - 下载对应 win-x64 压缩包（onnxruntime-win-x64-*.zip），取出里面的 lib/onnxruntime.dll',
      '',
      '【下载下来放在哪】（目标根目录已按当前电脑自动识别）',
      `• ${modelsDir}\\bge-small-zh-v1.5\\tokenizer.json`,
      `• ${modelsDir}\\bge-small-zh-v1.5\\onnx\\model_quantized.onnx`,
      `• ${modelsDir}\\onnxruntime.dll`,
      '目录不存在请先创建，放好后确认以上 3 个文件均存在且非空，不要修改其他无关目录。',
    ].join('\n');

    const p2 = [
      '请帮我把当前 AI 宿主接入统一控制台（Unified Console）的 MCP 服务，让 AI 能直接调用记忆库与办公室工具：',
      '',
      '【是什么 & 程序在哪】',
      '• 要接入的本地 stdio MCP 程序：console-mcp.exe',
      `• 当前电脑路径：${mcpBinPath}（独立发行包在 UC.exe 同级目录）`,
      '',
      '【配置怎么写 & 放哪】',
      '• 打开当前使用的 AI 宿主（如 Cursor、Claude Code、Codex、Antigravity 等）的 MCP 配置文件，新增一条 stdio 服务 "unified-console"：',
      `  - command 设为：${mcpBinPath}`,
      '  - env 设为：{"CONSOLE_AGENT_ID": "<你的宿主代号，小写字母开头如 cursor / claude / codex / antigravity>"}',
      `• 保存配置并重载 MCP 后，调用一次 console_status 确认已连上控制面（http://127.0.0.1:${controlPort}）。`,
    ].join('\n');

    const douyinBin = status?.dataDir
      ? `${status.dataDir.replace(/[\\/]+$/, '')}\\douyin\\bin\\douyin-open-cli.exe`
      : null;
    const p3 = [
      '抖音 CLI 是可选工具。已检测到就不用重装；不用抖音可以跳过。',
      '',
      '• 没检测到时，把从官方渠道获取的 Windows 可执行文件 douyin-open-cli.exe 放到下面的位置：',
      douyinBin ?? 'UC 数据目录 / douyin / bin / douyin-open-cli.exe',
      '• 放好后点「刷新」。也可在 PowerShell 用完整路径检查版本：',
      douyinBin ? `& '${douyinBin.replaceAll("'", "''")}' --version` : "& '抖音 CLI 的完整路径' --version",
      '• 自定义位置可用 DOUYIN_CLI_BIN 指定绝对路径，它优先于数据目录和 PATH。旧路径失效时，先修正或清除这个变量。改过环境变量后，需要完全退出并重新启动 UC 和控制面（只点刷新不会读取新环境）。',
      '• 抖音默认关闭。检测到文件后，到「媒体账号」手动开启「抖音 CLI」。',
    ].join('\n');

    return [p1, p2, p3] as const;
  }, [modelsDir, mcpBinPath, controlPort, status?.dataDir]);

  const manualMcpJson = useMemo(
    () =>
      JSON.stringify(
        {
          mcpServers: {
            'unified-console': {
              command: mcpBinPath,
              env: {
                CONSOLE_AGENT_ID: 'my-agent',
              },
            },
          },
        },
        null,
        2,
      ),
    [mcpBinPath],
  );

  if (!open) return null;

  const hasExplicitRefresh = Boolean(checkedSteps[step]);

  function goStep(next: StepId, dir: 1 | -1) {
    setDirection(dir);
    setShowManualJson(false);
    setStep(next);
  }

  async function handleCopyPrompt() {
    try {
      await navigator.clipboard.writeText(prompts[step]);
      setCopiedStep(step);
      onNotify('已复制提示词');
      window.setTimeout(() => {
        setCopiedStep((prev) => (prev === step ? null : prev));
      }, 2000);
    } catch {
      onNotify('复制失败，请手动选中文本复制');
    }
  }

  async function handleCopyJson() {
    try {
      await navigator.clipboard.writeText(manualMcpJson);
      onNotify('已复制 MCP JSON');
    } catch {
      onNotify('复制失败，请手动选中复制');
    }
  }

  async function handleRefreshClick() {
    await refresh(true);
  }

  async function handleOpenModels() {
    const opened = await openModelsDir();
    if (opened) {
      onNotify(`已打开：${opened}`);
    } else {
      onNotify('预览模式无法打开本地目录');
    }
  }

  const stepsMeta = [
    { index: 0 as StepId, short: '1 · 向量模型', title: '向量模型与推理引擎', done: step1Done },
    { index: 1 as StepId, short: '2 · 宿主接入', title: '宿主 MCP 接入', done: step2Done },
    { index: 2 as StepId, short: '3 · 抖音 CLI', title: '抖音 CLI（可选）', done: step3Done },
  ];

  const activeMeta = stepsMeta[step];
  const progressPct = ((step + 1) / 3) * 100;

  return (
    <div
      className={fromSplash ? undefined : 'backdrop-in'}
      data-closing={closing || undefined}
      style={{
        position: 'fixed',
        inset: 0,
        zIndex: fromSplash ? 55 : 75,
        background: fromSplash ? 'transparent' : 'var(--backdrop-scrim-soft)',
        backdropFilter: fromSplash ? undefined : 'blur(8px)',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        padding: '44px 20px 20px',
        pointerEvents: fromSplash ? 'none' : 'auto',
      }}
      onMouseDown={(e) => {
        if (!fromSplash && e.target === e.currentTarget) requestClose();
      }}
    >
      <div
        ref={revealRef}
        className={`glass-island-strong ${fromSplash ? '' : 'modal-pop'}`}
        data-closing={closing || undefined}
        style={{
          width: 'min(760px, 100%)',
          maxHeight: '84vh',
          display: 'flex',
          flexDirection: 'column',
          boxShadow: 'var(--modal-shadow)',
          overflow: 'hidden',
          pointerEvents: 'auto',
          ...(fromSplash
            ? {
                clipPath: 'inset(0px 50% 0px 50% round 22px)',
                opacity: 0,
              }
            : undefined),
        }}
      >
        {/* Top Bar */}
        <div
          style={{
            padding: '14px 22px',
            display: 'grid',
            gridTemplateColumns: '1fr auto 1fr',
            alignItems: 'center',
            gap: 12,
          }}
        >
          <div style={{ display: 'flex', alignItems: 'center', gap: 10, justifySelf: 'start' }}>
            <UcLogoMark width={30} height={18} />
            <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)', letterSpacing: '-0.01em' }}>
              快速开始
            </span>
          </div>

          <div
            className="segmented"
            aria-label="配置进度"
            style={{
              justifySelf: 'center',
              pointerEvents: 'none',
              userSelect: 'none',
              padding: 3,
              gap: 2,
            }}
          >
            {stepsMeta.map((item) => {
              const isActive = item.index === step;
              return (
                <div
                  key={item.index}
                  className={`segmented-btn ${isActive ? 'active' : ''}`}
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 6,
                    padding: '5px 12px',
                    fontSize: 11.5,
                    color: item.done || isActive ? 'var(--text-primary)' : 'var(--text-muted)',
                    fontWeight: isActive ? 600 : 500,
                    transition: 'color 0.22s ease, background 0.24s ease',
                  }}
                >
                  <span
                    className={`status-dot ${item.done ? 'online dot-pulse' : ''}`}
                    style={!item.done && isActive ? { background: 'var(--text-primary)' } : undefined}
                  />
                  <span>{item.short}</span>
                </div>
              );
            })}
          </div>

          <button
            className="icon-btn"
            onClick={requestClose}
            title="退出向导"
            aria-label="关闭"
            style={{ justifySelf: 'end', marginRight: -4 }}
          >
            <X size={16} />
          </button>
        </div>

        {/* Continuous Progress Rail */}
        <div style={{ position: 'relative', height: 2, background: 'var(--hairline)', flexShrink: 0 }}>
          <div
            style={{
              position: 'absolute',
              left: 0,
              top: 0,
              bottom: 0,
              width: `${progressPct}%`,
              background: currentDone
                ? 'var(--accent-green)'
                : 'linear-gradient(90deg, rgba(255,255,255,0.22), var(--text-primary))',
              boxShadow: currentDone ? '0 0 10px var(--accent-green-glow)' : undefined,
              transition: 'width 0.42s cubic-bezier(0.16, 1, 0.3, 1), background 0.25s ease',
            }}
          />
        </div>

        {/* Body：方向感知 clip-path + 轻量滑入切换 */}
        <div
          style={{
            padding: '20px 24px 18px',
            overflowY: 'auto',
            overflowX: 'hidden',
          }}
        >
          <div
            key={step}
            className={direction > 0 ? 'wizard-step-forward' : 'wizard-step-backward'}
            style={{
              display: 'flex',
              flexDirection: 'column',
              gap: 14,
            }}
          >
            {/* Step Title + Status Pill */}
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 14 }}>
              <div style={{ fontSize: 16.5, fontWeight: 600, color: 'var(--text-primary)', letterSpacing: '-0.015em' }}>
                {activeMeta.title}
              </div>

              <div
                key={`status-${step}-${nudgeKey}-${currentDone ? '1' : '0'}`}
                className={!currentDone && nudgeKey > 0 ? 'uc-nudge' : currentDone ? 'uc-unlock-pop' : undefined}
                style={{
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 7,
                  padding: '5px 12px',
                  borderRadius: 'var(--radius-pill)',
                  fontSize: 12,
                  fontWeight: currentDone ? 600 : 500,
                  flexShrink: 0,
                  background: currentDone ? 'rgba(69, 223, 164, 0.12)' : 'var(--surface-chip)',
                  border: currentDone ? '1px solid rgba(69, 223, 164, 0.36)' : '1px solid var(--border-glass)',
                  boxShadow: currentDone ? '0 0 18px rgba(69, 223, 164, 0.14)' : undefined,
                  color: currentDone ? 'var(--accent-green)' : 'var(--text-secondary)',
                  whiteSpace: 'nowrap',
                  transition:
                    'background 0.24s ease, border-color 0.24s ease, box-shadow 0.24s ease, color 0.24s ease, font-weight 0.24s ease',
                }}
              >
                <span className={`status-dot ${currentDone ? 'online dot-pulse' : ''}`} />
                {currentDone
                  ? step === 2 ? '已找到 CLI · 无需重装' : '检测成功 · 已就绪'
                  : hasExplicitRefresh
                    ? step === 2 ? '未找到 CLI · 可跳过' : '未检测到，装好后再点刷新'
                    : '待配置'}
              </div>
            </div>

            {/* Sub-items Verification Strip */}
            <div
              style={{
                padding: '8px 14px',
                borderRadius: 'var(--radius-control)',
                background: 'var(--surface-subtle)',
                border: '1px solid var(--hairline)',
                display: 'flex',
                flexWrap: 'wrap',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 10,
                fontSize: 11.5,
              }}
            >
              {step === 0 && (
                <>
                  <div className="mono" style={{ display: 'flex', flexWrap: 'wrap', gap: 16 }}>
                    {[
                      { label: 'model_quantized.onnx', ok: Boolean(status?.onnxModelExists) },
                      { label: 'tokenizer.json', ok: Boolean(status?.tokenizerExists) },
                      { label: 'onnxruntime.dll', ok: Boolean(status?.onnxRuntimePath) },
                    ].map((f) => (
                      <span
                        key={f.label}
                        style={{
                          display: 'inline-flex',
                          alignItems: 'center',
                          gap: 6,
                          color: f.ok ? 'var(--accent-green)' : 'var(--text-secondary)',
                          transition: 'color 0.2s ease',
                        }}
                      >
                        <span className={`status-dot ${f.ok ? 'online' : ''}`} />
                        {f.label}
                      </span>
                    ))}
                  </div>
                  <button
                    className="ghost-btn"
                    onClick={handleOpenModels}
                    style={{ padding: '4px 10px', fontSize: 11.5 }}
                  >
                    <FolderOpen size={12} />
                    打开模型目录
                  </button>
                </>
              )}

              {step === 1 && (
                <>
                  <div className="mono" style={{ display: 'flex', flexWrap: 'wrap', gap: 16 }}>
                    <span
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 6,
                        color: status?.mcpBinExists ? 'var(--accent-green)' : 'var(--text-secondary)',
                      }}
                    >
                      <span className={`status-dot ${status?.mcpBinExists ? 'online' : ''}`} />
                      console-mcp.exe
                    </span>
                    <span
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 6,
                        color: status?.hostConnected ? 'var(--accent-green)' : 'var(--text-secondary)',
                      }}
                    >
                      <span className={`status-dot ${status?.hostConnected ? 'online' : ''}`} />
                      {status?.hostConnected
                        ? `已接入：${status.registeredAgents.slice(0, 3).join(', ') || `在线租约 ${status.connectedHosts}`}`
                        : '未检测到宿主连入'}
                    </span>
                  </div>
                  <button
                    className="ghost-btn"
                    onClick={() => setShowManualJson((v) => !v)}
                    style={{ padding: '4px 10px', fontSize: 11.5 }}
                  >
                    手动 JSON
                    {showManualJson ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                  </button>
                </>
              )}

              {step === 2 && (
                <div className="mono" style={{ display: 'flex', alignItems: 'center', width: '100%', padding: '3px 0' }}>
                  <span
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 6,
                      color: step3Done ? 'var(--accent-green)' : 'var(--text-secondary)',
                    }}
                  >
                    <span className={`status-dot ${step3Done ? 'online' : ''}`} />
                    douyin-open-cli
                  </span>
                </div>
              )}
            </div>

            {step === 1 && showManualJson && (
              <div
                style={{
                  position: 'relative',
                  borderRadius: 'var(--radius-control)',
                  background: 'var(--bg-terminal)',
                  border: '1px solid var(--border-glass)',
                  padding: '10px 14px',
                  maxHeight: 150,
                  overflowY: 'auto',
                }}
              >
                <pre
                  className="mono"
                  style={{
                    margin: 0,
                    fontSize: 11.5,
                    color: 'var(--text-primary)',
                    overflowX: 'auto',
                    lineHeight: 1.5,
                  }}
                >
                  {manualMcpJson}
                </pre>
                <button
                  className="ghost-btn"
                  onClick={handleCopyJson}
                  style={{ position: 'absolute', top: 8, right: 8, padding: '4px 10px', fontSize: 11 }}
                >
                  <Copy size={11} />
                  复制 JSON
                </button>
              </div>
            )}

            {/* Prompt Card */}
            <div
              style={{
                borderRadius: 'var(--radius-card)',
                background: 'var(--bg-terminal)',
                border: copiedStep === step
                  ? '1px solid var(--border-strong)'
                  : currentDone
                    ? '1px solid rgba(69, 223, 164, 0.28)'
                    : '1px solid var(--border-glass)',
                boxShadow: 'var(--shadow-bubble)',
                overflow: 'hidden',
                transition: 'border-color 0.24s ease',
              }}
            >
              <div
                style={{
                  padding: '9px 15px',
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 10,
                  background: 'var(--surface-subtle)',
                  borderBottom: '1px solid var(--hairline)',
                }}
              >
                <span
                  className="mono"
                  style={{
                    fontSize: 11,
                    letterSpacing: '0.07em',
                    color: 'var(--text-muted)',
                    textTransform: 'uppercase',
                  }}
                >
                  Prompt
                </span>
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <button
                    className="ghost-btn"
                    onClick={handleCopyPrompt}
                    disabled={checking && !status}
                    style={{ padding: '4px 11px', fontSize: 12 }}
                  >
                    {copiedStep === step ? <Check size={13} style={{ color: 'var(--accent-green)' }} /> : <Copy size={13} />}
                    {copiedStep === step ? '已复制' : '复制'}
                  </button>
                  <button
                    className="ghost-btn"
                    onClick={handleRefreshClick}
                    disabled={checking}
                    style={{ padding: '4px 11px', fontSize: 12 }}
                  >
                    <RefreshCw size={13} className={checking ? 'uc-spin' : undefined} />
                    {checking ? '检测中...' : '刷新'}
                  </button>
                </div>
              </div>

              <div
                style={{
                  padding: '15px 18px',
                  whiteSpace: 'pre-wrap',
                  wordBreak: 'break-word',
                  fontFamily: 'var(--font-sans)',
                  fontSize: 12.5,
                  lineHeight: 1.72,
                  color: 'var(--text-primary)',
                  userSelect: 'text',
                }}
              >
                {prompts[step]}
              </div>
            </div>
          </div>
        </div>

        <div className="hairline" />

        {/* Footer Actions */}
        <div
          style={{
            padding: '14px 24px',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 12,
          }}
        >
          <div>
            {step > 0 && (
              <button
                className="ghost-btn"
                onClick={() => goStep((step - 1) as StepId, -1)}
              >
                <ArrowLeft size={13} />
                上一步
              </button>
            )}
          </div>

          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            {step < 2 ? (
              <>
                <button
                  className="ghost-btn"
                  disabled={currentDone}
                  onClick={() => goStep((step + 1) as StepId, 1)}
                >
                  跳过
                </button>
                <button
                  key={`next-${step}-${currentDone ? unlockKey : 0}`}
                  className={`primary-btn ${currentDone ? 'uc-unlock-pop' : ''}`}
                  disabled={!currentDone}
                  onClick={() => goStep((step + 1) as StepId, 1)}
                  style={
                    !currentDone
                      ? {
                          background: 'var(--btn-disabled-bg)',
                          color: 'var(--btn-disabled-fg)',
                          boxShadow: 'none',
                          opacity: 1,
                        }
                      : undefined
                  }
                >
                  下一步
                  <ArrowRight size={13} />
                </button>
              </>
            ) : (
              <button className="primary-btn" onClick={onClose}>
                进入
                <ArrowRight size={13} />
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
