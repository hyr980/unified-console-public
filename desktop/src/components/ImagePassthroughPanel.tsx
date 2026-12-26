import { useCallback, useEffect, useState } from 'react';
import { getTauriInvoke } from '../api/client';

/**
 * 远程成员「图片透传兼容」设置（默认关闭）。
 *
 * 定位：只对**本地可信配置**里列出的**已认证主体**（远端成员用的网关令牌条目 / OAuth 客户端）启用；
 * 未授权成员和关闭状态下一律原样透传（零额外编码）。主体标识是 bearer:<令牌id> / oauth:<clientId>，
 * 不按昵称、不接受请求自报。
 */
interface TokenRow {
  id: string;
  label: string;
  revoked?: boolean;
  scopes?: string[];
}

interface ImagePolicy {
  enabled: boolean;
  allowedPrincipals: string[];
  jpegTextFallback: boolean;
  maxBytes: number;
  jpegQuality: number;
  ttlSeconds: number;
  maxScale: number;
  jpegMaxLongEdge?: number;
  jpegMaxBytes?: number;
  jpegMaxBase64Bytes?: number;
}

const DEFAULTS: ImagePolicy = { enabled: false, allowedPrincipals: [], jpegTextFallback: false, maxBytes: 1500000, jpegQuality: 72, ttlSeconds: 120, maxScale: 4.0 };

export function ImagePassthroughPanel({ onNotify }: { onNotify: (msg: string) => void }) {
  const [policy, setPolicy] = useState<ImagePolicy>(DEFAULTS);
  const [tokens, setTokens] = useState<TokenRow[]>([]);
  const [oauthIds, setOauthIds] = useState<string[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const load = useCallback(async () => {
    const invoke = getTauriInvoke();
    if (!invoke) { setLoaded(true); return; }
    try {
      const p = await invoke<ImagePolicy>('image_passthrough_get');
      setPolicy({ ...DEFAULTS, ...p });
      setErr(null);
    } catch (e) { setErr(String(e)); }
    try {
      const st = await invoke<{ config?: { modules?: { custom?: Array<Record<string, unknown>> } }; tokens?: TokenRow[] }>('remote_mcp_status');
      const toks = (st as unknown as { tokens?: TokenRow[] })?.tokens ?? [];
      const custom = st?.config?.modules?.custom ?? [];
      const clients = custom.map((c) => String(c.client_id ?? c.clientId ?? '')).filter(Boolean);
      setTokens(Array.isArray(toks) ? toks : []);
      setOauthIds(clients);
      await invoke('remote_mcp_tokens_list').then((rows) => {
        if (Array.isArray(rows)) setTokens(rows as unknown as TokenRow[]);
      }).catch(() => {});
    } catch { /* 没起网关也没有字典，只留手填入口 */ }
    setLoaded(true);
  }, []);

  useEffect(() => { void load(); }, [load]);

  const save = useCallback(async (patch: Record<string, unknown>, okMsg: string) => {
    const invoke = getTauriInvoke();
    if (!invoke) { onNotify('预览模式无法保存'); return; }
    setBusy(true);
    try {
      const next = await invoke<ImagePolicy>('image_passthrough_set', { patch });
      setPolicy({ ...DEFAULTS, ...next });
      setErr(null);
      onNotify(okMsg);
    } catch (e) {
      setErr(String(e));
      onNotify(`保存失败：${String(e)}`);
    } finally { setBusy(false); }
  }, [onNotify]);

  const togglePrincipal = (pid: string) => {
    const has = policy.allowedPrincipals.includes(pid);
    const next = has ? policy.allowedPrincipals.filter((x) => x !== pid) : [...policy.allowedPrincipals, pid];
    void save({ allowedPrincipals: next }, has ? '已撤销该主体的图片透传' : '已授权该主体接收图片（立即生效）');
  };

  const active = tokens.filter((t) => !t.revoked);
  const known = Array.from(new Set([...active.map((t) => `bearer:${t.id}`), ...oauthIds.map((c) => `oauth:${c}`), ...policy.allowedPrincipals]));

  return (
    <div style={{ borderRadius: 14, border: '1px solid var(--border-glass)', padding: 14, display: 'grid', gap: 10, background: 'rgba(255,255,255,0.02)' }}>
      <div style={{ display: 'flex', alignItems: 'center', gap: 10, flexWrap: 'wrap' }}>
        <div style={{ fontSize: 14, fontWeight: 700 }}>图片透传兼容（远程成员）</div>
        <span style={{ fontSize: 12, color: 'var(--text-secondary)' }}>
          默认关闭。只对下面勾选、且经认证的远端主体把「本次已授权截图」作为图片附到工具结果里；其他成员（如 Dot）保持原结果、不做任何额外编码。
        </span>
        <span style={{ flex: 1 }} />
        <button
          className="ghost-btn"
          disabled={busy || !loaded}
          aria-pressed={policy.enabled}
          onClick={() => void save({ enabled: !policy.enabled }, policy.enabled ? '图片透传已关闭（所有成员恢复原结果）' : '图片透传已开启（仅对已授权的可信主体生效）')}
          style={{ borderColor: policy.enabled ? 'var(--accent-green)' : undefined }}
        >
          {policy.enabled ? '已开启 · 点此关闭' : '已关闭 · 点此开启'}
        </button>
      </div>

      {!loaded && <div style={{ fontSize: 12, color: 'var(--text-secondary)' }}>正在读取策略…</div>}
      {err && <div role="alert" style={{ fontSize: 12, color: '#ffd666' }}>{err}</div>}

      <div style={{ display: 'grid', gap: 6 }}>
        <div style={{ fontSize: 12.5, color: 'var(--text-secondary)' }}>授权给哪些已认证主体（按凭据 id，不按昵称；授权/撤销立即生效）</div>
        {known.length === 0 && (
          <div style={{ fontSize: 12, color: 'var(--text-tertiary)' }}>
            还没有可选的远程令牌/客户端。请先在上方远程 MCP 网关创建一个专用令牌（例如给网页版 Gemini 用），再回来授权。
          </div>
        )}
        {known.map((pid) => {
          const checked = policy.allowedPrincipals.includes(pid);
          const tk = active.find((t) => `bearer:${t.id}` === pid);
          return (
            <label key={pid} style={{ display: 'flex', alignItems: 'center', gap: 8, fontSize: 12.5 }}>
              <input type="checkbox" checked={checked} disabled={busy} onChange={() => togglePrincipal(pid)} />
              <span className="mono" style={{ fontSize: 12 }}>{pid}</span>
              <span style={{ color: 'var(--text-secondary)' }}>{tk ? `· ${tk.label}` : pid.startsWith('oauth:') ? '· OAuth 客户端' : '· 已撤销或未列出'}</span>
            </label>
          );
        })}
      </div>

      <div style={{ display: 'flex', alignItems: 'center', gap: 14, flexWrap: 'wrap', fontSize: 12.5 }}>
        <label style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
          <input type="checkbox" checked={policy.jpegTextFallback} disabled={busy} onChange={(e) => void save({ jpegTextFallback: e.target.checked }, e.target.checked ? '已切换为 JPEG Base64 文本回退（适合只收文字的成员）' : '已切换为标准 MCP image 块')} />
          只收文字的成员：压缩为 JPEG 后以 Base64 文本回退
        </label>
        <span style={{ color: 'var(--text-secondary)' }}>单张上限 {(policy.maxBytes / 1000000).toFixed(2)} MB · JPEG 质量 {policy.jpegQuality} · 回退预算：长边 ≤{policy.jpegMaxLongEdge ?? 1024} / JPEG ≤{Math.round((policy.jpegMaxBytes ?? 73728) / 1024)} KiB / Base64 ≤{Math.round((policy.jpegMaxBase64Bytes ?? 98304) / 1024)} KiB · 截图记录有效 {policy.ttlSeconds} 秒</span>
      </div>
      <div style={{ fontSize: 11.5, color: 'var(--text-tertiary)' }}>
        只处理本次工具结果里由 UC 服务端签发的截图（browser_control screenshot 返回的 screenshotId），并校验归属（成员/会话/目标）、类型、大小、有效期；取不到可信图片时明确报原因，不假称已透传。压缩回退超出长边 1024 / JPEG 72KiB / Base64 96KiB 任一项时继续降质量与尺寸，仍不行就明确失败，不发送超限文本。外部模块只回元数据（附件 ID/路径/宽高）且没有可信解析器时，只给失败原因，不会按路径读文件。
      </div>
    </div>
  );
}
