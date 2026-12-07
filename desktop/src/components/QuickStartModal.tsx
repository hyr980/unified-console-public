import { useEffect, useMemo, useState } from 'react';
import { CheckCircle2, CircleAlert, Copy, FolderOpen, RefreshCw, Sparkles, X } from 'lucide-react';
import { getQuickStartStatus, openModelsDir, type QuickStartStatus } from '../api/client';

interface QuickStartModalProps {
  open: boolean;
  initialDismissed: boolean;
  onDismissChange: (dismissed: boolean) => void;
  onClose: () => void;
  onNotify: (msg: string) => void;
}

function StatusPill({ ok, okText, warnText }: { ok: boolean; okText: string; warnText: string }) {
  return (
    <span
      style={{
        display: 'inline-flex',
        alignItems: 'center',
        gap: 4,
        padding: '2px 8px',
        borderRadius: 999,
        fontSize: 11,
        fontWeight: 500,
        background: ok ? 'rgba(34, 197, 94, 0.14)' : 'rgba(245, 158, 11, 0.14)',
        color: ok ? '#22c55e' : '#f59e0b',
        border: `1px solid ${ok ? 'rgba(34, 197, 94, 0.28)' : 'rgba(245, 158, 11, 0.28)'}`,
        whiteSpace: 'nowrap',
      }}
    >
      {ok ? <CheckCircle2 size={12} /> : <CircleAlert size={12} />}
      {ok ? okText : warnText}
    </span>
  );
}

export function QuickStartModal({
  open,
  initialDismissed,
  onDismissChange,
  onClose,
  onNotify,
}: QuickStartModalProps) {
  const [status, setStatus] = useState<QuickStartStatus | null>(null);
  const [checking, setChecking] = useState(false);
  const [dontAutoShow, setDontAutoShow] = useState(initialDismissed);

  async function refresh() {
    setChecking(true);
    try {
      const res = await getQuickStartStatus();
      if (res) setStatus(res);
    } finally {
      setChecking(false);
    }
  }

  useEffect(() => {
    if (open) {
      setDontAutoShow(initialDismissed);
      refresh();
    }
  }, [open, initialDismissed]);

  const mcpJson = useMemo(() => {
    const cmd = status?.mcpBinPath || 'D:\\UnifiedConsole\\console-mcp.exe';
    return JSON.stringify(
      {
        mcpServers: {
          'unified-console': {
            command: cmd,
            env: {
              CONSOLE_AGENT_ID: 'my-agent',
            },
          },
        },
      },
      null,
      2,
    );
  }, [status?.mcpBinPath]);

  if (!open) return null;

  async function handleOpenModels() {
    const opened = await openModelsDir();
    if (opened) {
      onNotify(`已打开模型目录：${opened}`);
    } else {
      onNotify('当前为预览模式，无法直接打开本地目录');
    }
  }

  async function handleCopyMcp() {
    try {
      await navigator.clipboard.writeText(mcpJson);
      onNotify('已复制通用 MCP 配置 JSON');
    } catch {
      onNotify('复制失败，请手动选中复制');
    }
  }

  const allModelsOk = Boolean(status?.modelReady && status?.onnxRuntimePath);

  return (
    <div
      style={{
        position: 'fixed',
        inset: 0,
        zIndex: 80,
        background: 'rgba(6, 10, 18, 0.52)',
        backdropFilter: 'blur(6px)',
        display: 'flex',
        alignItems: 'center',
        justifyContent: 'center',
        padding: 20,
      }}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="glass-island-strong modal-pop"
        style={{
          width: 'min(680px, 100%)',
          maxHeight: '86vh',
          display: 'flex',
          flexDirection: 'column',
          borderRadius: 16,
          boxShadow: 'var(--modal-shadow)',
          overflow: 'hidden',
        }}
      >
        {/* Header */}
        <div
          style={{
            padding: '16px 20px 12px',
            display: 'flex',
            alignItems: 'flex-start',
            justifyContent: 'space-between',
            gap: 12,
            borderBottom: '1px solid var(--border-subtle)',
          }}
        >
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <div style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 15, fontWeight: 600 }}>
              <Sparkles size={16} style={{ color: 'var(--accent)' }} />
              快速开始 · 自备外部资源引导
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
              发行包仅含纯自研程序，不含第三方模型权重、个人凭据或外部 CLI。请按需将自备文件放入以下指定路径：
            </div>
          </div>
          <button
            className="btn-ghost"
            onClick={onClose}
            aria-label="关闭"
            style={{ padding: 6, borderRadius: 8 }}
          >
            <X size={16} />
          </button>
        </div>

        {/* Body */}
        <div
          style={{
            padding: '14px 20px',
            overflowY: 'auto',
            display: 'flex',
            flexDirection: 'column',
            gap: 12,
          }}
        >
          {/* Card 1: Models & ONNX Runtime */}
          <section
            style={{
              padding: '12px 14px',
              borderRadius: 12,
              background: 'var(--surface-2)',
              border: '1px solid var(--border-subtle)',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
              <div style={{ fontSize: 13, fontWeight: 600 }}>
                1. 记忆库语义模型与 ONNX 运行库（推荐自备）
              </div>
              <StatusPill ok={allModelsOk} okText="已就绪" warnText="未放齐（当前仅词面检索）" />
            </div>

            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.55 }}>
              不放也能正常启动与读写记忆；放入后自动启用语义向量检索。请将文件放到{' '}
              <span style={{ color: 'var(--text-primary)', fontWeight: 500 }}>
                {status?.isPortable ? '便携模型目录' : '系统模型目录'}
              </span>
              ：
            </div>

            <div
              style={{
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'space-between',
                gap: 8,
                padding: '7px 10px',
                borderRadius: 8,
                background: 'var(--surface-1)',
                border: '1px solid var(--border-subtle)',
                fontSize: 11.5,
                fontFamily: 'var(--font-mono)',
              }}
            >
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {status?.modelsDir || '%LOCALAPPDATA%\\UnifiedConsole\\models'}
              </span>
              <button
                className="btn-secondary"
                onClick={handleOpenModels}
                style={{ padding: '4px 10px', fontSize: 11.5, display: 'inline-flex', alignItems: 'center', gap: 5, flexShrink: 0 }}
              >
                <FolderOpen size={13} />
                打开模型目录
              </button>
            </div>

            <div style={{ display: 'grid', gridTemplateColumns: '1fr', gap: 4, fontSize: 11.5, fontFamily: 'var(--font-mono)' }}>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                <span>bge-small-zh-v1.5\onnx\model_quantized.onnx</span>
                <StatusPill ok={Boolean(status?.onnxModelExists)} okText="已有" warnText="缺少" />
              </div>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                <span>bge-small-zh-v1.5\tokenizer.json</span>
                <StatusPill ok={Boolean(status?.tokenizerExists)} okText="已有" warnText="缺少" />
              </div>
              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
                <span>onnxruntime.dll（放模型根目录或同级目录）</span>
                <StatusPill ok={Boolean(status?.onnxRuntimePath)} okText="已有" warnText="缺少" />
              </div>
            </div>

            <div style={{ fontSize: 11.5, color: 'var(--text-tertiary)', lineHeight: 1.5 }}>
              获取方式：模型可从 HuggingFace 搜索 <code style={{ fontFamily: 'var(--font-mono)' }}>Xenova/bge-small-zh-v1.5</code>（底座 <code style={{ fontFamily: 'var(--font-mono)' }}>BAAI/bge-small-zh-v1.5</code>）下载量化版；
              <code style={{ fontFamily: 'var(--font-mono)' }}>onnxruntime.dll</code> 可从微软 <code style={{ fontFamily: 'var(--font-mono)' }}>microsoft/onnxruntime</code> Releases（win-x64）获取。
            </div>
          </section>

          {/* Card 2: Host MCP */}
          <section
            style={{
              padding: '12px 14px',
              borderRadius: 12,
              background: 'var(--surface-2)',
              border: '1px solid var(--border-subtle)',
              display: 'flex',
              flexDirection: 'column',
              gap: 8,
            }}
          >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8 }}>
              <div style={{ fontSize: 13, fontWeight: 600 }}>2. 宿主 MCP 接入（让 AI 助手连上控制台）</div>
              <StatusPill ok={Boolean(status?.mcpBinExists)} okText="console-mcp 已就位" warnText="未找到 console-mcp" />
            </div>
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', lineHeight: 1.5 }}>
              支持任意 stdio MCP 宿主（Cursor / Claude Code / Codex / Antigravity 等）。将下方配置写入宿主 MCP 设置，并把 <code style={{ fontFamily: 'var(--font-mono)' }}>CONSOLE_AGENT_ID</code> 改为你的成员代号即可（启动宿主时会自动拉起控制面）：
            </div>
            <div style={{ position: 'relative' }}>
              <pre
                style={{
                  margin: 0,
                  padding: '9px 11px',
                  borderRadius: 8,
                  background: 'var(--surface-1)',
                  border: '1px solid var(--border-subtle)',
                  fontSize: 11,
                  fontFamily: 'var(--font-mono)',
                  overflowX: 'auto',
                  lineHeight: 1.45,
                }}
              >
                {mcpJson}
              </pre>
              <button
                className="btn-secondary"
                onClick={handleCopyMcp}
                style={{
                  position: 'absolute',
                  top: 6,
                  right: 6,
                  padding: '4px 9px',
                  fontSize: 11,
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                }}
              >
                <Copy size={12} />
                复制配置
              </button>
            </div>
          </section>

          {/* Card 3: Optional Douyin CLI */}
          <section
            style={{
              padding: '10px 14px',
              borderRadius: 12,
              background: 'var(--surface-2)',
              border: '1px solid var(--border-subtle)',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'space-between',
              gap: 12,
            }}
          >
            <div style={{ display: 'flex', flexDirection: 'column', gap: 2 }}>
              <div style={{ fontSize: 12.5, fontWeight: 600 }}>3. 抖音 CLI（可选，默认关闭）</div>
              <div style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                仅开启抖音插件时需要：自备 <code style={{ fontFamily: 'var(--font-mono)' }}>douyin-open-cli</code> 并加入 PATH 或设 <code style={{ fontFamily: 'var(--font-mono)' }}>DOUYIN_CLI_BIN</code>。
              </div>
            </div>
            <StatusPill ok={Boolean(status?.douyinCliFound)} okText="已检测到" warnText="未安装（不影响其他功能）" />
          </section>
        </div>

        {/* Footer */}
        <div
          style={{
            padding: '12px 20px',
            borderTop: '1px solid var(--border-subtle)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 12,
          }}
        >
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6, fontSize: 12, color: 'var(--text-secondary)', cursor: 'pointer' }}>
            <input
              type="checkbox"
              checked={dontAutoShow}
              onChange={(e) => {
                const next = e.target.checked;
                setDontAutoShow(next);
                onDismissChange(next);
              }}
            />
            下次启动不再自动弹出（可在「设置」随时打开）
          </label>
          <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
            <button
              className="btn-secondary"
              onClick={refresh}
              disabled={checking}
              style={{ padding: '6px 12px', fontSize: 12, display: 'inline-flex', alignItems: 'center', gap: 5 }}
            >
              <RefreshCw size={13} className={checking ? 'spin' : undefined} />
              {checking ? '检测中...' : '重新检测'}
            </button>
            <button className="btn-primary" onClick={onClose} style={{ padding: '6px 16px', fontSize: 12 }}>
              进入控制台
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}
