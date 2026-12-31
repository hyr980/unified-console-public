import type {
  CustomModuleConfig,
  CustomModuleTransport,
  HubGatewayConfig,
} from '../../api/tunnel';

export type HubTab = 'modules' | 'auth';
export type ModalMode = 'stdio' | 'http' | 'json';

export interface CustomModuleDraft {
  editingId: string | null;
  id: string;
  name: string;
  enabled: boolean;
  transport: CustomModuleTransport;
  command: string;
  argsText: string;
  envText: string;
  cwd: string;
  url: string;
  headersText: string;
  toolPrefix: string;
  timeoutMs: string;
  disabledTools: string[];
  lazy: boolean;
}

export function emptyDraft(): CustomModuleDraft {
  return {
    editingId: null,
    id: '',
    name: '',
    enabled: true,
    transport: 'stdio',
    command: '',
    argsText: '',
    envText: '',
    cwd: '',
    url: 'http://127.0.0.1:',
    headersText: '',
    toolPrefix: '',
    timeoutMs: '30000',
    disabledTools: [],
    lazy: true,
  };
}

export function moduleToDraft(m: CustomModuleConfig): CustomModuleDraft {
  const envText = Object.entries(m.env || {})
    .map(([k, v]) => `${k}=${v}`)
    .join('\n');
  const headersText = Object.entries(m.headers || {})
    .map(([k, v]) => `${k}: ${v}`)
    .join('\n');
  return {
    editingId: m.id,
    id: m.id,
    name: m.name,
    enabled: m.enabled,
    transport: m.transport,
    command: m.command ?? '',
    argsText: (m.args || []).join('\n'),
    envText,
    cwd: m.cwd ?? '',
    url: m.url ?? 'http://127.0.0.1:',
    headersText,
    toolPrefix: m.toolPrefix ?? `${m.id}__`,
    timeoutMs: String(m.timeoutMs || 30000),
    disabledTools: [...(m.disabledTools || [])],
    lazy: m.lazy ?? true,
  };
}

export function parseArgsText(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.includes('\n')) {
    return trimmed
      .split(/\r?\n/)
      .map((s) => s.trim())
      .filter(Boolean);
  }
  // Simple shell-like splitting respecting quotes
  const out: string[] = [];
  let cur = '';
  let quote: '"' | "'" | null = null;
  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i];
    if (quote) {
      if (ch === quote) quote = null;
      else cur += ch;
    } else if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur);
        cur = '';
      }
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

export function parseKvLines(raw: string, sep: '=' | ':'): Record<string, string> {
  const map: Record<string, string> = {};
  for (const line of raw.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    const idx = trimmed.indexOf(sep);
    if (idx <= 0) continue;
    const k = trimmed.slice(0, idx).trim();
    const v = trimmed.slice(idx + 1).trim();
    if (k) map[k] = v;
  }
  return map;
}

export function draftToModule(d: CustomModuleDraft): CustomModuleConfig {
  const id = d.id.trim().toLowerCase();
  const timeoutNum = Math.max(2000, Math.min(120000, Number(d.timeoutMs) || 30000));
  return {
    id,
    name: d.name.trim() || id,
    enabled: d.enabled,
    transport: d.transport,
    command: d.transport === 'stdio' ? d.command.trim() : null,
    args: d.transport === 'stdio' ? parseArgsText(d.argsText) : [],
    env: d.transport === 'stdio' ? parseKvLines(d.envText, '=') : {},
    cwd: d.transport === 'stdio' && d.cwd.trim() ? d.cwd.trim() : null,
    url: d.transport === 'http' ? d.url.trim() : null,
    headers: d.transport === 'http' ? parseKvLines(d.headersText, ':') : {},
    toolPrefix: d.toolPrefix.trim() || `${id}__`,
    disabledTools: d.disabledTools,
    timeoutMs: timeoutNum,
    lazy: d.lazy,
  };
}

export function cloneConfig(cfg: HubGatewayConfig): HubGatewayConfig {
  return JSON.parse(JSON.stringify(cfg)) as HubGatewayConfig;
}
