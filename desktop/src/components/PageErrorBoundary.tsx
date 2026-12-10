import { Component, type ReactNode } from 'react';

interface Props {
  children: ReactNode;
  /** 出错时显示在标题里，方便定位是哪个板块 */
  label: string;
}

interface State {
  error: Error | null;
  stack: string;
}

/**
 * 板块级错误边界（2026-12-09）。
 *
 * 为什么加：Git 页重做后出现「整页全黑」，但 WebView2 进程还活着（Responding=True）——
 * 说明不是崩溃而是 React 渲染抛异常后把整棵树卸掉了。没有边界的话页面上什么都不剩，
 * 连报错都看不到，只能靠猜。
 *
 * ⚠️ 这是**诊断手段**，不是修复：它把错误显示出来，定位到之后要修根因。
 * 稳定后可以留着（其它板块同样受益），但别把它当「已修好」的证据。
 */
export class PageErrorBoundary extends Component<Props, State> {
  state: State = { error: null, stack: '' };

  static getDerivedStateFromError(error: Error): State {
    return { error, stack: error.stack ?? '' };
  }

  componentDidCatch(error: Error, info: { componentStack?: string }) {
    // 打到控制台，devtools 里也能看到
    console.error('[PageErrorBoundary]', this.props.label, error, info.componentStack);
  }

  render() {
    const { error, stack } = this.state;
    if (!error) return this.props.children;
    return (
      <div
        style={{
          position: 'fixed',
          top: 48,
          bottom: 16,
          left: 0,
          right: 0,
          overflow: 'auto',
          padding: 24,
          background: 'var(--bg-canvas)',
          color: 'var(--text-primary)',
          fontSize: 12.5,
          zIndex: 'var(--z-modal)',
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 12, marginBottom: 10 }}>
          <div style={{ fontSize: 15, fontWeight: 600, color: 'var(--accent-red)' }}>
            {this.props.label} 渲染出错
          </div>
          <button
            type="button"
            className="ghost-btn"
            style={{ fontSize: 12, padding: '4px 12px' }}
            onClick={() => this.setState({ error: null, stack: '' })}
          >
            重试渲染
          </button>
        </div>
        <div className="mono" style={{ marginBottom: 12, color: 'var(--text-primary)' }}>
          {error.message}
        </div>
        <pre
          className="mono"
          style={{
            margin: 0,
            padding: 12,
            borderRadius: 'var(--radius-sm)',
            background: 'var(--surface-input)',
            border: '1px solid var(--hairline)',
            fontSize: 11,
            lineHeight: 1.5,
            whiteSpace: 'pre-wrap',
            wordBreak: 'break-all',
            color: 'var(--text-secondary)',
          }}
        >
          {stack || '（没有堆栈）'}
        </pre>
      </div>
    );
  }
}
