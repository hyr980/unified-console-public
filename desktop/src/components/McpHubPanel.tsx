import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  AlertTriangle,
  Check,
  ChevronDown,
  Copy,
  Eye,
  EyeOff,
  KeyRound,
  Lock,
  Pencil,
  Plug,
  Plus,
  RefreshCw,
  RotateCcw,
  Server,
  Shield,
  Terminal,
  Trash2,
  Wrench,
  X,
} from 'lucide-react';
import { fetchOfficeMembers } from '../api/client';
import type { OfficeMember } from '../api/types';
import {
  type BuiltinModuleConfig,
  type CustomModuleConfig,
  type CustomModuleTransport,
  type DiscoveredExternalTool,
  type HubGatewayConfig,
  type HubSnapshotDto,
  type ProbeModuleResult,
  applyRemoteMcpHubConfig,
  createHubBearerToken,
  getRemoteMcpHubSnapshot,
  parseExternalMcpJson,
  probeRemoteMcpModule,
  revokeHubBearerTokenById,
  revokeHubOAuthClient,
  rotateHubBearerTokenById,
  setHubBearerTokenModules,
  setHubOAuthClientModules,
  startRemoteMcpGateway,
  stopRemoteMcpGateway,
} from '../api/tunnel';
import { usePresence } from '../hooks/usePresence';
import { copyText } from '../utils/clipboard';

interface McpHubPanelProps {
  onNotify: (msg: string) => void;
  onGatewayChange?: () => void;
  syncSeq?: number;
}

type HubTab = 'modules' | 'auth';
type ModalMode = 'stdio' | 'http' | 'json';

interface CustomModuleDraft {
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

function ToggleSwitch({
  checked,
  disabled,
  label,
  onToggle,
}: {
  checked: boolean;
  disabled?: boolean;
  label: string;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      data-checked={checked ? 'true' : 'false'}
      aria-label={label}
      disabled={disabled}
      onClick={(e) => {
        e.stopPropagation();
        onToggle();
      }}
      className="toggle-switch"
    />
  );
}

function emptyDraft(): CustomModuleDraft {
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

function moduleToDraft(m: CustomModuleConfig): CustomModuleDraft {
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

function parseArgsText(raw: string): string[] {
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

function parseKvLines(raw: string, sep: '=' | ':'): Record<string, string> {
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

function draftToModule(d: CustomModuleDraft): CustomModuleConfig {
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

function cloneConfig(cfg: HubGatewayConfig): HubGatewayConfig {
  return JSON.parse(JSON.stringify(cfg)) as HubGatewayConfig;
}

export function McpHubPanel({ onNotify, onGatewayChange, syncSeq = 0 }: McpHubPanelProps) {
  const [snapshot, setSnapshot] = useState<HubSnapshotDto | null>(null);
  const [draftConfig, setDraftConfig] = useState<HubGatewayConfig | null>(null);
  const [tab, setTab] = useState<HubTab>('modules');
  const [busy, setBusy] = useState(false);
  const [applying, setApplying] = useState(false);
  const [expandedModules, setExpandedModules] = useState<Record<string, boolean>>({});
  const [probedTools, setProbedTools] = useState<Record<string, DiscoveredExternalTool[]>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const [armedDeleteId, setArmedDeleteId] = useState<string | null>(null);
  const [officeMembers, setOfficeMembers] = useState<OfficeMember[]>([]);
  const [memberMenuOpen, setMemberMenuOpen] = useState(false);
  const memberMenuRef = useRef<HTMLDivElement | null>(null);
  const memberMenuPresence = usePresence(memberMenuOpen, 140);

  // Add / Edit Custom Module Modal
  const [modalOpen, setModalOpen] = useState(false);
  const [modalMode, setModalMode] = useState<ModalMode>('stdio');
  const [modDraft, setModDraft] = useState<CustomModuleDraft>(emptyDraft);
  const [jsonInput, setJsonInput] = useState('');
  const [modalError, setModalError] = useState<string | null>(null);
  const [modalProbing, setModalProbing] = useState(false);
  const [modalProbeRes, setModalProbeRes] = useState<ProbeModuleResult | null>(null);
  const modalPresence = usePresence(modalOpen, 220);

  // Auth / Token UI states
  const [newTokenLabel, setNewTokenLabel] = useState('');
  const [freshToken, setFreshToken] = useState<{ label: string; scope: string; token: string } | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const [showConsentKey, setShowConsentKey] = useState(false);
  const [expandedAuthId, setExpandedAuthId] = useState<string | null>(null);
  const dirtyRef = useRef(false);
  const timersRef = useRef<number[]>([]);
  useEffect(() => () => {
    for (const id of timersRef.current) window.clearTimeout(id);
    timersRef.current = [];
  }, []);

  const isDirty = useMemo(() => {
    if (!snapshot || !draftConfig) return false;
    return (
      JSON.stringify(snapshot.config.modules) !== JSON.stringify(draftConfig.modules) ||
      (snapshot.config.standardAgentId ?? '') !== (draftConfig.standardAgentId ?? '')
    );
  }, [snapshot, draftConfig]);

  useEffect(() => {
    dirtyRef.current = isDirty;
  }, [isDirty]);

  const loadSnapshot = useCallback(async (preserveDraftIfDirty = true) => {
    try {
      const snap = await getRemoteMcpHubSnapshot();
      setSnapshot(snap);
      if (!preserveDraftIfDirty || !dirtyRef.current) {
        setDraftConfig(cloneConfig(snap.config));
      }
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '读取 MCP 网关状态失败');
    }
  }, [onNotify]);

  useEffect(() => {
    void loadSnapshot(false);
  }, [loadSnapshot]);

  useEffect(() => {
    let cancelled = false;
    void fetchOfficeMembers()
      .then((res) => {
        if (!cancelled && Array.isArray(res.members)) {
          setOfficeMembers(res.members);
        }
      })
      .catch(() => {
        // ignore if office backend is temporarily offline
      });
    return () => {
      cancelled = true;
    };
  }, [syncSeq]);

  useEffect(() => {
    if (!memberMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (memberMenuRef.current && !memberMenuRef.current.contains(e.target as Node)) {
        setMemberMenuOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setMemberMenuOpen(false);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [memberMenuOpen]);

  useEffect(() => {
    if (syncSeq > 0) {
      void loadSnapshot(true);
    }
  }, [syncSeq, loadSnapshot]);

  useEffect(() => {
    if (!modalOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setModalOpen(false);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [modalOpen]);

  const allModuleChoices = useMemo(() => {
    if (!snapshot || !draftConfig) return [] as Array<{ id: string; name: string }>;
    const list: Array<{ id: string; name: string }> = [];
    for (const b of snapshot.builtinCatalog) {
      if (b.id === 'uc.maint') continue;
      list.push({ id: b.id, name: b.name });
    }
    for (const c of draftConfig.modules.custom) {
      list.push({ id: c.id, name: c.name || c.id });
    }
    return list;
  }, [snapshot, draftConfig]);

  const externalStatusMap = useMemo(() => {
    const m = new Map<string, HubSnapshotDto['externalStatuses'][number]>();
    for (const s of snapshot?.externalStatuses ?? []) {
      m.set(s.id, s);
    }
    return m;
  }, [snapshot]);

  const draftToolSummary = useMemo(() => {
    if (!snapshot || !draftConfig) return { resident: 0, folded: 0, maint: 0 };
    let resident = 0;
    let folded = 0;
    let maint = 0;
    for (const meta of snapshot.builtinCatalog) {
      const b = draftConfig.modules.builtins[meta.id];
      if (!b?.enabled) continue;
      const cnt = b.enabledTools.length;
      if (meta.id === 'uc.maint') {
        maint += cnt;
      } else if (b.lazy) {
        folded += cnt;
      } else {
        resident += cnt;
      }
    }
    for (const c of draftConfig.modules.custom) {
      if (!c.enabled) continue;
      const live = externalStatusMap.get(c.id);
      const cached = probedTools[c.id];
      const list = live && live.tools.length > 0 ? live.tools : cached ?? [];
      const cnt =
        list.length > 0
          ? list.filter((t) => !c.disabledTools.includes(t.rawName)).length
          : live?.enabledTools ?? 0;
      if (c.lazy) folded += cnt;
      else resident += cnt;
    }
    return { resident, folded, maint };
  }, [snapshot, draftConfig, externalStatusMap, probedTools]);

  // ── Draft mutation helpers ──────────────────────────────────────────────────

  const updateBuiltin = (modId: string, updater: (cur: BuiltinModuleConfig) => BuiltinModuleConfig) => {
    setDraftConfig((prev) => {
      if (!prev) return prev;
      const cur = prev.modules.builtins[modId] ?? { enabled: false, enabledTools: [], readOnly: false };
      return {
        ...prev,
        modules: {
          ...prev.modules,
          builtins: {
            ...prev.modules.builtins,
            [modId]: updater(cur),
          },
        },
      };
    });
  };

  const toggleBuiltinTool = (modId: string, toolName: string) => {
    updateBuiltin(modId, (cur) => {
      const exists = cur.enabledTools.includes(toolName);
      const nextTools = exists
        ? cur.enabledTools.filter((t) => t !== toolName)
        : [...cur.enabledTools, toolName];
      return { ...cur, enabledTools: nextTools };
    });
  };

  const updateCustomModule = (id: string, updater: (cur: CustomModuleConfig) => CustomModuleConfig) => {
    setDraftConfig((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        modules: {
          ...prev.modules,
          custom: prev.modules.custom.map((c) => (c.id === id ? updater(c) : c)),
        },
      };
    });
  };

  const toggleCustomTool = (modId: string, rawName: string) => {
    updateCustomModule(modId, (cur) => {
      const disabled = cur.disabledTools.includes(rawName);
      const next = disabled
        ? cur.disabledTools.filter((t) => t !== rawName)
        : [...cur.disabledTools, rawName];
      return { ...cur, disabledTools: next };
    });
  };

  const removeCustomModule = (id: string) => {
    if (armedDeleteId !== id) {
      setArmedDeleteId(id);
      const tid = window.setTimeout(() => {
        timersRef.current = timersRef.current.filter((x) => x !== tid);
        setArmedDeleteId((cur) => (cur === id ? null : cur));
      }, 3000);
      timersRef.current.push(tid);
      return;
    }
    setArmedDeleteId(null);
    setDraftConfig((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        modules: {
          ...prev.modules,
          custom: prev.modules.custom.filter((c) => c.id !== id),
        },
      };
    });
  };

  // ── Gateway actions ─────────────────────────────────────────────────────────

  const handleApply = async (forceReload = false) => {
    if (!draftConfig || applying) return;
    setApplying(true);
    try {
      const next = await applyRemoteMcpHubConfig(draftConfig, forceReload);
      setSnapshot(next);
      setDraftConfig(cloneConfig(next.config));
      onGatewayChange?.();
      onNotify(
        next.running
          ? `已重新封装并生效（标准 ${next.standardToolsCount} 工具${next.maintToolsCount > 0 ? ` · 维护 ${next.maintToolsCount}` : ''}）`
          : '配置已保存（启动网关后生效）',
      );
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '应用封装失败');
    } finally {
      setApplying(false);
    }
  };

  const handleToggleGateway = async () => {
    if (!snapshot || busy) return;
    setBusy(true);
    try {
      if (snapshot.running) {
        await stopRemoteMcpGateway();
        onNotify('MCP 聚合网关已停止');
      } else {
        if (isDirty && draftConfig) {
          await applyRemoteMcpHubConfig(draftConfig, false);
        }
        await startRemoteMcpGateway();
        onNotify('MCP 聚合网关已启动');
      }
      await loadSnapshot(false);
      onGatewayChange?.();
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '网关启停失败');
    } finally {
      setBusy(false);
    }
  };

  const handleProbeExisting = async (m: CustomModuleConfig) => {
    if (probingId) return;
    setProbingId(m.id);
    try {
      const res = await probeRemoteMcpModule(m);
      if (res.ok) {
        setProbedTools((prev) => ({ ...prev, [m.id]: res.tools }));
        setExpandedModules((prev) => ({ ...prev, [m.id]: true }));
        onNotify(`${m.name} 探测成功：${res.tools.length} 个工具（${res.latencyMs}ms）`);
      } else {
        onNotify(`${m.name} 探测失败：${res.error ?? '未知错误'}`);
      }
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '探测失败');
    } finally {
      setProbingId(null);
    }
  };

  // ── Add / Edit Custom Module Modal ──────────────────────────────────────────

  const openAddModal = () => {
    setModDraft(emptyDraft());
    setModalMode('stdio');
    setJsonInput('');
    setModalError(null);
    setModalProbeRes(null);
    setModalOpen(true);
  };

  const openEditModal = (m: CustomModuleConfig) => {
    setModDraft(moduleToDraft(m));
    setModalMode(m.transport);
    setJsonInput('');
    setModalError(null);
    setModalProbeRes(null);
    setModalOpen(true);
  };

  const handleModalProbe = async () => {
    setModalError(null);
    const built = draftToModule({ ...modDraft, transport: modalMode === 'http' ? 'http' : 'stdio' });
    if (!built.id) {
      setModalError('请先填写模块 ID');
      return;
    }
    setModalProbing(true);
    try {
      const res = await probeRemoteMcpModule(built);
      setModalProbeRes(res);
      if (!res.ok) {
        setModalError(res.error ?? '探测失败');
      }
    } catch (e) {
      setModalError(e instanceof Error ? e.message : '探测失败');
    } finally {
      setModalProbing(false);
    }
  };

  const handleSaveModal = () => {
    if (!draftConfig) return;
    setModalError(null);

    if (modalMode === 'json') {
      try {
        const imported = parseExternalMcpJson(jsonInput);
        setDraftConfig((prev) => {
          if (!prev) return prev;
          const existingIds = new Set(prev.modules.custom.map((c) => c.id));
          const merged = [...prev.modules.custom];
          for (const item of imported) {
            let finalId = item.id;
            let n = 2;
            while (existingIds.has(finalId)) {
              finalId = `${item.id}_${n}`;
              n += 1;
            }
            existingIds.add(finalId);
            merged.push({ ...item, id: finalId, toolPrefix: `${finalId}__` });
          }
          return { ...prev, modules: { ...prev.modules, custom: merged } };
        });
        setModalOpen(false);
        onNotify(`已导入 ${imported.length} 个模块到草稿，点击「应用并封装」生效`);
      } catch (e) {
        setModalError(e instanceof Error ? e.message : 'JSON 解析失败');
      }
      return;
    }

    const built = draftToModule({ ...modDraft, transport: modalMode });
    if (!built.id || !/^[a-z0-9][a-z0-9_-]{0,31}$/.test(built.id) || built.id === 'uc' || built.id.startsWith('uc.')) {
      setModalError('模块 ID 需为小写字母/数字/-/_，且不能以 uc 开头');
      return;
    }
    if (built.transport === 'stdio' && !built.command) {
      setModalError('请填写启动命令（command）');
      return;
    }
    if (built.transport === 'http') {
      try {
        const u = new URL(built.url ?? '');
        const h = u.hostname.toLowerCase();
        if (h !== '127.0.0.1' && h !== 'localhost' && h !== '[::1]' && h !== '::1') {
          setModalError('仅允许本机回环地址（127.0.0.1 / localhost）');
          return;
        }
      } catch {
        setModalError('请输入合法的本地 HTTP URL');
        return;
      }
    }

    const dup = draftConfig.modules.custom.some(
      (c) => c.id === built.id && c.id !== modDraft.editingId,
    );
    if (dup) {
      setModalError(`模块 ID "${built.id}" 已存在`);
      return;
    }

    setDraftConfig((prev) => {
      if (!prev) return prev;
      const list = modDraft.editingId
        ? prev.modules.custom.map((c) => (c.id === modDraft.editingId ? built : c))
        : [...prev.modules.custom, built];
      return { ...prev, modules: { ...prev.modules, custom: list } };
    });
    if (modalProbeRes?.ok && modalProbeRes.tools.length > 0) {
      setProbedTools((prev) => ({ ...prev, [built.id]: modalProbeRes.tools }));
    }
    setExpandedModules((prev) => ({ ...prev, [built.id]: true }));
    setModalOpen(false);
  };

  // ── Token & OAuth Client Actions ────────────────────────────────────────────

  const handleCopy = async (key: string, text: string, label: string) => {
    try {
      await copyText(text);
      setCopiedKey(key);
      const tid = window.setTimeout(() => {
        timersRef.current = timersRef.current.filter((x) => x !== tid);
        setCopiedKey((c) => (c === key ? null : c));
      }, 1500);
      timersRef.current.push(tid);
      onNotify(`已复制${label}`);
    } catch {
      onNotify('复制失败');
    }
  };

  const handleCreateBearer = async (scope: 'mcp:standard' | 'mcp:maint') => {
    setBusy(true);
    try {
      const label = newTokenLabel.trim() || (scope === 'mcp:maint' ? '维护专用令牌' : '标准令牌');
      const created = await createHubBearerToken(label, scope);
      setFreshToken({ label: created.label, scope, token: created.token });
      setNewTokenLabel('');
      await loadSnapshot(true);
      onGatewayChange?.();
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '生成令牌失败');
    } finally {
      setBusy(false);
    }
  };

  const handleRotateBearer = async (id: string) => {
    setBusy(true);
    try {
      const created = await rotateHubBearerTokenById(id);
      setFreshToken({
        label: created.label,
        scope: created.scopes.join(' '),
        token: created.token,
      });
      await loadSnapshot(true);
      onGatewayChange?.();
      onNotify('令牌已轮换');
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '轮换失败');
    } finally {
      setBusy(false);
    }
  };

  const handleRevokeBearer = async (id: string) => {
    setBusy(true);
    try {
      await revokeHubBearerTokenById(id);
      await loadSnapshot(true);
      onGatewayChange?.();
      onNotify('令牌已吊销');
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '吊销失败');
    } finally {
      setBusy(false);
    }
  };

  const handleToggleTokenModule = async (id: string, current: string[], modId: string) => {
    // Empty means "all enabled non-maint modules"; first click narrows from all -> all except or single
    const allIds = allModuleChoices.map((m) => m.id);
    const base = current.length === 0 ? allIds : current;
    const next = base.includes(modId)
      ? base.filter((x) => x !== modId)
      : [...base, modId];
    const normalized = next.length >= allIds.length && allIds.every((x) => next.includes(x)) ? [] : next;
    if (normalized.length === 0 && next.length === 0) {
      onNotify('至少保留一个模块');
      return;
    }
    try {
      await setHubBearerTokenModules(id, normalized);
      await loadSnapshot(true);
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '更新令牌模块权限失败');
    }
  };

  const handleToggleClientModule = async (clientId: string, current: string[], modId: string) => {
    const allIds = allModuleChoices.map((m) => m.id);
    const base = current.length === 0 ? allIds : current;
    const next = base.includes(modId)
      ? base.filter((x) => x !== modId)
      : [...base, modId];
    const normalized = next.length >= allIds.length && allIds.every((x) => next.includes(x)) ? [] : next;
    if (normalized.length === 0 && next.length === 0) {
      onNotify('至少保留一个模块');
      return;
    }
    try {
      await setHubOAuthClientModules(clientId, normalized);
      await loadSnapshot(true);
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '更新客户端模块权限失败');
    }
  };

  const handleToggleClientMaint = async (clientId: string, currentModules: string[], allowMaint: boolean) => {
    try {
      await setHubOAuthClientModules(clientId, currentModules, allowMaint);
      await loadSnapshot(true);
      onNotify(allowMaint ? '已加入维护白名单' : '已移出维护白名单');
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '更新维护白名单失败');
    }
  };

  const handleRevokeOAuthClient = async (clientId: string, remove: boolean) => {
    setBusy(true);
    try {
      await revokeHubOAuthClient(clientId, remove);
      await loadSnapshot(true);
      onNotify(remove ? '已移除 OAuth 客户端并吊销令牌' : '已吊销该客户端令牌');
    } catch (e) {
      onNotify(e instanceof Error ? e.message : '吊销失败');
    } finally {
      setBusy(false);
    }
  };

  const activeTokens = (snapshot?.bearerTokens ?? []).filter((t) => !t.revoked);

  return (
    <>
      <div
        className="glass-island enter-left"
        style={{
          minWidth: 0,
          minHeight: 0,
          borderRadius: 'var(--radius-island)',
          padding: 16,
          display: 'flex',
          flexDirection: 'column',
          gap: 12,
        }}
      >
        {/* Header Bar */}
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            gap: 10,
            flexWrap: 'wrap',
          }}
        >
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 10, minWidth: 0, flexWrap: 'wrap' }}>
            <Server size={15} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
            <span style={{ fontSize: 13.5, fontWeight: 600, color: 'var(--text-primary)' }}>
              MCP 聚合网关
            </span>
            <span
              className={snapshot?.running ? 'status-dot online' : 'status-dot'}
              title={snapshot?.running ? '运行中' : '未启动'}
            />
            <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              {snapshot?.bindAddr ?? `127.0.0.1:${snapshot?.config.port ?? 19399}`}
            </span>
            <span
              className="mono"
              style={{
                fontSize: 11,
                padding: '1px 8px',
                borderRadius: 'var(--radius-pill)',
                background: 'var(--surface-chip)',
                border: '1px solid var(--border-glass)',
                color: 'var(--text-secondary)',
              }}
            >
              {draftToolSummary.folded > 0
                ? `常驻 ${draftToolSummary.resident} · 折叠 ${draftToolSummary.folded}`
                : `${draftToolSummary.resident} 工具`}
              {draftToolSummary.maint > 0 ? ` · 维护 ${draftToolSummary.maint}` : ''}
            </span>
            {draftConfig && (
              <div ref={memberMenuRef} style={{ position: 'relative', display: 'inline-flex', alignItems: 'center' }}>
                <button
                  type="button"
                  aria-label="选择成员卡身份"
                  aria-haspopup="listbox"
                  aria-expanded={memberMenuOpen}
                  onClick={() => setMemberMenuOpen((v) => !v)}
                  style={{
                    height: 24,
                    padding: '0 8px',
                    borderRadius: 'var(--radius-pill)',
                    background: 'var(--surface-chip)',
                    border: memberMenuOpen ? '1px solid var(--border-strong)' : '1px solid var(--border-glass)',
                    color: 'var(--text-primary)',
                    fontSize: 11,
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 5,
                    cursor: 'pointer',
                  }}
                >
                  <span style={{ color: 'var(--text-muted)' }}>成员</span>
                  <span className="mono" style={{ fontWeight: 500 }}>
                    {(() => {
                      const curId = draftConfig.standardAgentId ?? '';
                      if (!curId) return '未绑定';
                      const found = officeMembers.find((m) => m.id === curId);
                      return found && found.name && found.name !== found.id
                        ? `${found.name} (${found.id})`
                        : curId;
                    })()}
                  </span>
                  <ChevronDown
                    size={11}
                    style={{
                      color: 'var(--text-muted)',
                      transform: memberMenuOpen ? 'rotate(180deg)' : 'rotate(0deg)',
                      transition: 'transform 160ms ease',
                    }}
                  />
                </button>
                {memberMenuPresence.present && (
                  <div
                    role="listbox"
                    className="glass-island-strong uc-menu-pop"
                    data-closing={memberMenuPresence.closing || undefined}
                    style={{
                      position: 'absolute',
                      top: 'calc(100% + 6px)',
                      left: 0,
                      minWidth: 180,
                      maxHeight: 240,
                      overflowY: 'auto',
                      padding: 4,
                      borderRadius: 'var(--radius-card)',
                      zIndex: 'var(--z-popover, 60)',
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 2,
                    }}
                  >
                    {officeMembers.length === 0 ? (
                      <div style={{ padding: '6px 8px', fontSize: 11.5, color: 'var(--text-muted)' }}>
                        暂无成员卡
                      </div>
                    ) : (
                      officeMembers.map((m) => {
                        const active = draftConfig.standardAgentId === m.id;
                        return (
                          <button
                            key={m.id}
                            type="button"
                            role="option"
                            aria-selected={active}
                            onClick={() => {
                              setDraftConfig((prev) =>
                                prev ? { ...prev, standardAgentId: m.id } : prev,
                              );
                              setMemberMenuOpen(false);
                            }}
                            style={{
                              display: 'flex',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: 8,
                              padding: '6px 8px',
                              borderRadius: 'var(--radius-control)',
                              background: active ? 'var(--surface-chip)' : 'transparent',
                              border: 'none',
                              color: 'var(--text-primary)',
                              fontSize: 12,
                              cursor: 'pointer',
                              textAlign: 'left',
                            }}
                          >
                            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, minWidth: 0 }}>
                              <span style={{ fontWeight: active ? 600 : 400 }}>{m.name || m.id}</span>
                              <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                                {m.id}
                              </span>
                            </span>
                            {active && <Check size={12} style={{ color: 'var(--accent-green)', flexShrink: 0 }} />}
                          </button>
                        );
                      })
                    )}
                  </div>
                )}
              </div>
            )}
          </div>

          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            <div className="segmented" role="tablist" aria-label="网关视图">
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'modules'}
                className={`segmented-btn${tab === 'modules' ? ' active' : ''}`}
                onClick={() => setTab('modules')}
                style={{ fontSize: 11.5, padding: '3px 10px' }}
              >
                模块与工具
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'auth'}
                className={`segmented-btn${tab === 'auth' ? ' active' : ''}`}
                onClick={() => setTab('auth')}
                style={{ fontSize: 11.5, padding: '3px 10px' }}
              >
                令牌与授权
              </button>
            </div>

            {tab === 'modules' && (
              <button
                type="button"
                className="ghost-btn"
                disabled={!draftConfig}
                onClick={openAddModal}
                style={{
                  height: 28,
                  padding: '0 10px',
                  borderRadius: 'var(--radius-control)',
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  fontSize: 12,
                }}
              >
                <Plus size={13} />
                外部模块
              </button>
            )}

            {isDirty && snapshot && (
              <button
                type="button"
                className="ghost-btn"
                title="撤销未应用的修改"
                disabled={applying}
                onClick={() => setDraftConfig(cloneConfig(snapshot.config))}
                style={{
                  height: 28,
                  padding: '0 9px',
                  borderRadius: 'var(--radius-control)',
                  display: 'inline-flex',
                  alignItems: 'center',
                  gap: 4,
                  fontSize: 12,
                }}
              >
                <RotateCcw size={12} />
                还原
              </button>
            )}

            <button
              type="button"
              className={isDirty ? 'primary-btn' : 'ghost-btn'}
              disabled={!draftConfig || applying || (!isDirty && !snapshot?.running)}
              onClick={() => void handleApply(!isDirty && Boolean(snapshot?.running))}
              style={{
                height: 28,
                padding: '0 11px',
                borderRadius: 'var(--radius-control)',
                display: 'inline-flex',
                alignItems: 'center',
                gap: 5,
                fontSize: 12,
              }}
            >
              <RefreshCw size={12.5} className={applying ? 'spin-icon' : undefined} />
              {isDirty
                ? snapshot?.running
                  ? '应用并封装'
                  : '保存配置'
                : snapshot?.running
                  ? '重封装'
                  : '已同步'}
            </button>

            <button
              type="button"
              className={snapshot?.running ? 'ghost-btn danger' : 'primary-btn'}
              disabled={!snapshot || busy}
              onClick={() => void handleToggleGateway()}
              style={{
                height: 28,
                padding: '0 11px',
                borderRadius: 'var(--radius-control)',
                fontSize: 12,
              }}
            >
              {snapshot?.running ? '停止网关' : '启动网关'}
            </button>
          </div>
        </div>

        <div className="hairline" />

        {/* Body */}
        <div
          key={tab}
          className="enter-swap"
          style={{
            flex: 1,
            minHeight: 0,
            overflowY: 'auto',
            overflowX: 'hidden',
            minWidth: 0,
            display: 'flex',
            flexDirection: 'column',
            gap: 14,
            paddingRight: 2,
          }}
        >
          {tab === 'modules' && snapshot && draftConfig && (
            <>
              {/* Section 1: UC Built-in Modules */}
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-secondary)' }}>
                    UC 内置模块
                  </span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {snapshot.builtinCatalog.filter((m) => draftConfig.modules.builtins[m.id]?.enabled).length} /{' '}
                    {snapshot.builtinCatalog.length} 已启用
                  </span>
                </div>

                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {snapshot.builtinCatalog.map((meta) => {
                    const modCfg = draftConfig.modules.builtins[meta.id] ?? {
                      enabled: false,
                      enabledTools: [],
                      readOnly: meta.supportsReadOnly,
                    };
                    const open = Boolean(expandedModules[meta.id]);
                    const maintBlocked = meta.requiresMaintAuth && !snapshot.maintAuthConfigured;

                    return (
                      <div
                        key={meta.id}
                        style={{
                          borderRadius: 'var(--radius-card)',
                          background: 'var(--surface-subtle)',
                          border: '1px solid var(--border-glass)',
                          overflow: 'hidden',
                        }}
                      >
                        <div
                          onClick={() =>
                            setExpandedModules((p) => ({ ...p, [meta.id]: !p[meta.id] }))
                          }
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 10,
                            padding: '10px 12px',
                            cursor: 'pointer',
                          }}
                        >
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
                            <ToggleSwitch
                              checked={modCfg.enabled}
                              disabled={maintBlocked}
                              label={`启用 ${meta.name}`}
                              onToggle={() =>
                                updateBuiltin(meta.id, (cur) => {
                                  const nextEnabled = !cur.enabled;
                                  const nextTools =
                                    nextEnabled && cur.enabledTools.length === 0
                                      ? meta.tools
                                          .filter((t) => t.defaultEnabled)
                                          .map((t) => t.name)
                                      : cur.enabledTools;
                                  return { ...cur, enabled: nextEnabled, enabledTools: nextTools };
                                })
                              }
                            />
                            <div style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                              <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                                <span style={{ fontSize: 13, fontWeight: 500, color: 'var(--text-primary)' }}>
                                  {meta.name}
                                </span>
                                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                  {meta.id}
                                </span>
                                {meta.requiresMaintAuth && (
                                  <span
                                    className="mono"
                                    style={{
                                      fontSize: 10.5,
                                      padding: '1px 6px',
                                      borderRadius: 'var(--radius-pill)',
                                      background: maintBlocked
                                        ? 'var(--accent-amber-soft)'
                                        : 'var(--surface-chip)',
                                      color: maintBlocked
                                        ? 'var(--accent-amber)'
                                        : 'var(--text-secondary)',
                                      border: '1px solid var(--border-glass)',
                                    }}
                                  >
                                    {snapshot.maintAuthConfigured
                                      ? `维护者: ${snapshot.maintOwnerAgentId ?? '已配置'}`
                                      : '未配置维护凭据'}
                                  </span>
                                )}
                              </div>
                            </div>
                          </div>

                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                            {meta.id !== 'uc.maint' && (
                              <button
                                type="button"
                                className="ghost-btn"
                                title={modCfg.lazy ? '折叠进 hub_tools 按需加载' : '常驻直接暴露在 tools/list'}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  updateBuiltin(meta.id, (cur) => ({ ...cur, lazy: !cur.lazy }));
                                }}
                                style={{
                                  height: 22,
                                  padding: '0 8px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 11,
                                  color: modCfg.lazy ? 'var(--text-muted)' : 'var(--text-primary)',
                                }}
                              >
                                {modCfg.lazy ? '折叠' : '常驻'}
                              </button>
                            )}
                            {meta.supportsReadOnly && (
                              <button
                                type="button"
                                className="ghost-btn"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  updateBuiltin(meta.id, (cur) => ({ ...cur, readOnly: !cur.readOnly }));
                                }}
                                style={{
                                  height: 22,
                                  padding: '0 8px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 11,
                                  color: modCfg.readOnly ? 'var(--text-secondary)' : 'var(--accent-amber)',
                                }}
                              >
                                {modCfg.readOnly ? '只读' : '读写'}
                              </button>
                            )}
                            <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                              {modCfg.enabledTools.length}/{meta.tools.length}
                            </span>
                            <ChevronDown
                              size={14}
                              style={{
                                color: 'var(--text-muted)',
                                transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
                                transition: 'transform 180ms ease',
                              }}
                            />
                          </div>
                        </div>

                        <div className="accordion-grid" data-open={open ? 'true' : 'false'}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                borderTop: '1px solid var(--hairline)',
                                padding: '10px 12px',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 8,
                              }}
                            >
                              <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 6 }}>
                                <button
                                  type="button"
                                  className="ghost-btn"
                                  onClick={() =>
                                    updateBuiltin(meta.id, (cur) => ({
                                      ...cur,
                                      enabledTools: meta.tools
                                        .filter((t) => t.defaultEnabled)
                                        .map((t) => t.name),
                                    }))
                                  }
                                  style={{ height: 22, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                                >
                                  默认
                                </button>
                                <button
                                  type="button"
                                  className="ghost-btn"
                                  onClick={() =>
                                    updateBuiltin(meta.id, (cur) => ({
                                      ...cur,
                                      enabledTools: meta.tools.map((t) => t.name),
                                    }))
                                  }
                                  style={{ height: 22, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                                >
                                  全选
                                </button>
                                <button
                                  type="button"
                                  className="ghost-btn"
                                  onClick={() =>
                                    updateBuiltin(meta.id, (cur) => ({ ...cur, enabledTools: [] }))
                                  }
                                  style={{ height: 22, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                                >
                                  清空
                                </button>
                              </div>

                              <div
                                style={{
                                  display: 'grid',
                                  gridTemplateColumns: 'repeat(auto-fill, minmax(210px, 1fr))',
                                  gap: 6,
                                }}
                              >
                                {meta.tools.map((tool) => {
                                  const checked = modCfg.enabledTools.includes(tool.name);
                                  return (
                                    <button
                                      key={tool.name}
                                      type="button"
                                      onClick={() => toggleBuiltinTool(meta.id, tool.name)}
                                      style={{
                                        display: 'flex',
                                        alignItems: 'center',
                                        justifyContent: 'space-between',
                                        gap: 8,
                                        padding: '7px 10px',
                                        borderRadius: 'var(--radius-control)',
                                        background: checked
                                          ? 'var(--surface-chip)'
                                          : 'transparent',
                                        border: `1px solid ${
                                          checked ? 'var(--border-glass-strong, var(--border-glass))' : 'var(--hairline)'
                                        }`,
                                        opacity: modCfg.enabled ? 1 : 0.55,
                                        textAlign: 'left',
                                        cursor: 'pointer',
                                      }}
                                    >
                                      <div style={{ minWidth: 0, display: 'flex', flexDirection: 'column', gap: 1 }}>
                                        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 5 }}>
                                          <span
                                            className="mono"
                                            style={{
                                              fontSize: 11.5,
                                              fontWeight: 500,
                                              color: checked
                                                ? 'var(--text-primary)'
                                                : 'var(--text-muted)',
                                              overflow: 'hidden',
                                              textOverflow: 'ellipsis',
                                              whiteSpace: 'nowrap',
                                            }}
                                          >
                                            {tool.name}
                                          </span>
                                          {tool.highRisk && (
                                            <span
                                              style={{
                                                width: 5,
                                                height: 5,
                                                borderRadius: '50%',
                                                background: 'var(--accent-amber)',
                                                flexShrink: 0,
                                              }}
                                              title="写操作或高权限"
                                            />
                                          )}
                                        </div>
                                        <span
                                          style={{
                                            fontSize: 11,
                                            color: 'var(--text-muted)',
                                            overflow: 'hidden',
                                            textOverflow: 'ellipsis',
                                            whiteSpace: 'nowrap',
                                          }}
                                        >
                                          {tool.summary}
                                        </span>
                                      </div>
                                      <span
                                        style={{
                                          width: 16,
                                          height: 16,
                                          borderRadius: 4,
                                          display: 'inline-flex',
                                          alignItems: 'center',
                                          justifyContent: 'center',
                                          background: checked ? 'var(--accent-green)' : 'var(--surface-input)',
                                          border: checked ? 'none' : '1px solid var(--border-glass)',
                                          color: '#fff',
                                          flexShrink: 0,
                                        }}
                                      >
                                        {checked && <Check size={11} />}
                                      </span>
                                    </button>
                                  );
                                })}
                              </div>
                            </div>
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>

              <div className="hairline" />

              {/* Section 2: Custom External Modules */}
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span style={{ fontSize: 12, fontWeight: 600, color: 'var(--text-secondary)' }}>
                    自定义外部模块
                  </span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {draftConfig.modules.custom.length} 个模块
                  </span>
                </div>

                {draftConfig.modules.custom.length === 0 ? (
                  <div
                    style={{
                      padding: '20px 12px',
                      borderRadius: 'var(--radius-card)',
                      border: '1px dashed var(--border-glass)',
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'center',
                      gap: 10,
                    }}
                  >
                    <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>暂无自定义外部模块</span>
                    <button
                      type="button"
                      className="ghost-btn"
                      onClick={openAddModal}
                      style={{
                        height: 26,
                        padding: '0 10px',
                        borderRadius: 'var(--radius-control)',
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 4,
                        fontSize: 11.5,
                      }}
                    >
                      <Plus size={12.5} />
                      添加模块
                    </button>
                  </div>
                ) : (
                  <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                    {draftConfig.modules.custom.map((mod) => {
                      const live = externalStatusMap.get(mod.id);
                      const tools =
                        live && live.tools.length > 0
                          ? live.tools
                          : probedTools[mod.id] ?? [];
                      const enabledCount = tools.filter(
                        (t) => !mod.disabledTools.includes(t.rawName),
                      ).length;
                      const open = Boolean(expandedModules[mod.id]);
                      const dotCls =
                        live?.status === 'running'
                          ? 'status-dot online'
                          : live?.status === 'error'
                            ? 'status-dot error'
                            : 'status-dot';
                      const prefix = mod.toolPrefix?.trim() || `${mod.id}__`;

                      return (
                        <div
                          key={mod.id}
                          style={{
                            borderRadius: 'var(--radius-card)',
                            background: 'var(--surface-subtle)',
                            border: '1px solid var(--border-glass)',
                            overflow: 'hidden',
                          }}
                        >
                          <div
                            onClick={() =>
                              setExpandedModules((p) => ({ ...p, [mod.id]: !p[mod.id] }))
                            }
                            style={{
                              display: 'flex',
                              alignItems: 'center',
                              justifyContent: 'space-between',
                              gap: 10,
                              padding: '10px 12px',
                              cursor: 'pointer',
                            }}
                          >
                            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 10, minWidth: 0 }}>
                              <ToggleSwitch
                                checked={mod.enabled}
                                label={`启用 ${mod.name}`}
                                onToggle={() =>
                                  updateCustomModule(mod.id, (c) => ({ ...c, enabled: !c.enabled }))
                                }
                              />
                              <span className={dotCls} />
                              <div style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                                  <span style={{ fontSize: 13, fontWeight: 500, color: 'var(--text-primary)' }}>
                                    {mod.name}
                                  </span>
                                  <span
                                    className="mono"
                                    style={{
                                      fontSize: 10.5,
                                      padding: '1px 6px',
                                      borderRadius: 'var(--radius-pill)',
                                      background: 'var(--surface-chip)',
                                      border: '1px solid var(--border-glass)',
                                      color: 'var(--text-secondary)',
                                    }}
                                  >
                                    {mod.transport.toUpperCase()}
                                  </span>
                                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                    {prefix}*
                                  </span>
                                </div>
                                <span
                                  className="mono"
                                  style={{
                                    fontSize: 11,
                                    color: 'var(--text-muted)',
                                    overflow: 'hidden',
                                    textOverflow: 'ellipsis',
                                    whiteSpace: 'nowrap',
                                  }}
                                >
                                  {mod.transport === 'stdio'
                                    ? `${mod.command ?? ''} ${(mod.args || []).join(' ')}`.trim()
                                    : mod.url ?? ''}
                                </span>
                              </div>
                            </div>

                            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexShrink: 0 }}>
                              <button
                                type="button"
                                className="ghost-btn"
                                title={mod.lazy ? '折叠进 hub_tools 按需加载' : '常驻直接暴露在 tools/list'}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  updateCustomModule(mod.id, (c) => ({ ...c, lazy: !c.lazy }));
                                }}
                                style={{
                                  height: 22,
                                  padding: '0 8px',
                                  borderRadius: 'var(--radius-pill)',
                                  fontSize: 11,
                                  color: mod.lazy ? 'var(--text-muted)' : 'var(--text-primary)',
                                }}
                              >
                                {mod.lazy ? '折叠' : '常驻'}
                              </button>
                              <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                                {tools.length > 0 ? `${enabledCount}/${tools.length}` : '未探测'}
                              </span>
                              <button
                                type="button"
                                className="icon-btn"
                                title="探测工具"
                                disabled={probingId === mod.id}
                                onClick={(e) => {
                                  e.stopPropagation();
                                  void handleProbeExisting(mod);
                                }}
                              >
                                <Wrench size={13} className={probingId === mod.id ? 'spin-icon' : undefined} />
                              </button>
                              <button
                                type="button"
                                className="icon-btn"
                                title="编辑"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  openEditModal(mod);
                                }}
                              >
                                <Pencil size={13} />
                              </button>
                              <button
                                type="button"
                                className={armedDeleteId === mod.id ? 'ghost-btn danger' : 'icon-btn'}
                                title="删除"
                                onClick={(e) => {
                                  e.stopPropagation();
                                  removeCustomModule(mod.id);
                                }}
                                style={
                                  armedDeleteId === mod.id
                                    ? { height: 24, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }
                                    : undefined
                                }
                              >
                                {armedDeleteId === mod.id ? '确认删除' : <Trash2 size={13} />}
                              </button>
                              <ChevronDown
                                size={14}
                                style={{
                                  color: 'var(--text-muted)',
                                  transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
                                  transition: 'transform 180ms ease',
                                }}
                              />
                            </div>
                          </div>

                          {live?.error && (
                            <div
                              style={{
                                padding: '6px 12px',
                                borderTop: '1px solid var(--hairline)',
                                background: 'var(--accent-red-bg)',
                                color: 'var(--text-danger-soft)',
                                fontSize: 11.5,
                                display: 'flex',
                                alignItems: 'center',
                                gap: 6,
                              }}
                            >
                              <AlertTriangle size={12.5} style={{ flexShrink: 0 }} />
                              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis' }}>
                                {live.error}
                              </span>
                            </div>
                          )}

                          <div className="accordion-grid" data-open={open ? 'true' : 'false'}>
                            <div className="accordion-inner">
                              <div
                                style={{
                                  borderTop: '1px solid var(--hairline)',
                                  padding: '10px 12px',
                                  display: 'flex',
                                  flexDirection: 'column',
                                  gap: 8,
                                }}
                              >
                                {tools.length === 0 ? (
                                  <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                                    <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                                      尚未获取工具表
                                    </span>
                                    <button
                                      type="button"
                                      className="ghost-btn"
                                      disabled={probingId === mod.id}
                                      onClick={() => void handleProbeExisting(mod)}
                                      style={{ height: 24, padding: '0 9px', fontSize: 11.5, borderRadius: 'var(--radius-control)' }}
                                    >
                                      立即探测
                                    </button>
                                  </div>
                                ) : (
                                  <>
                                    <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'flex-end', gap: 6 }}>
                                      <button
                                        type="button"
                                        className="ghost-btn"
                                        onClick={() =>
                                          updateCustomModule(mod.id, (c) => ({ ...c, disabledTools: [] }))
                                        }
                                        style={{ height: 22, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                                      >
                                        全选
                                      </button>
                                      <button
                                        type="button"
                                        className="ghost-btn"
                                        onClick={() =>
                                          updateCustomModule(mod.id, (c) => ({
                                            ...c,
                                            disabledTools: tools.map((t) => t.rawName),
                                          }))
                                        }
                                        style={{ height: 22, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                                      >
                                        全禁
                                      </button>
                                    </div>
                                    <div
                                      style={{
                                        display: 'grid',
                                        gridTemplateColumns: 'repeat(auto-fill, minmax(220px, 1fr))',
                                        gap: 6,
                                      }}
                                    >
                                      {tools.map((t) => {
                                        const checked = !mod.disabledTools.includes(t.rawName);
                                        return (
                                          <button
                                            key={t.rawName}
                                            type="button"
                                            onClick={() => toggleCustomTool(mod.id, t.rawName)}
                                            style={{
                                              display: 'flex',
                                              alignItems: 'center',
                                              justifyContent: 'space-between',
                                              gap: 8,
                                              padding: '7px 10px',
                                              borderRadius: 'var(--radius-control)',
                                              background: checked ? 'var(--surface-chip)' : 'transparent',
                                              border: `1px solid ${checked ? 'var(--border-glass)' : 'var(--hairline)'}`,
                                              opacity: mod.enabled ? 1 : 0.55,
                                              textAlign: 'left',
                                              cursor: 'pointer',
                                            }}
                                          >
                                            <div style={{ minWidth: 0, display: 'flex', flexDirection: 'column', gap: 1 }}>
                                              <span
                                                className="mono"
                                                style={{
                                                  fontSize: 11.5,
                                                  fontWeight: 500,
                                                  color: checked ? 'var(--text-primary)' : 'var(--text-muted)',
                                                  overflow: 'hidden',
                                                  textOverflow: 'ellipsis',
                                                  whiteSpace: 'nowrap',
                                                }}
                                              >
                                                {prefix}
                                                {t.rawName}
                                              </span>
                                              {t.description && (
                                                <span
                                                  style={{
                                                    fontSize: 11,
                                                    color: 'var(--text-muted)',
                                                    overflow: 'hidden',
                                                    textOverflow: 'ellipsis',
                                                    whiteSpace: 'nowrap',
                                                  }}
                                                >
                                                  {t.description}
                                                </span>
                                              )}
                                            </div>
                                            <span
                                              style={{
                                                width: 16,
                                                height: 16,
                                                borderRadius: 4,
                                                display: 'inline-flex',
                                                alignItems: 'center',
                                                justifyContent: 'center',
                                                background: checked ? 'var(--accent-green)' : 'var(--surface-input)',
                                                border: checked ? 'none' : '1px solid var(--border-glass)',
                                                color: '#fff',
                                                flexShrink: 0,
                                              }}
                                            >
                                              {checked && <Check size={11} />}
                                            </span>
                                          </button>
                                        );
                                      })}
                                    </div>
                                  </>
                                )}
                              </div>
                            </div>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </>
          )}

          {tab === 'auth' && snapshot && (
            <>
              {/* Owner Consent Key */}
              <div
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  gap: 10,
                  padding: '10px 12px',
                  borderRadius: 'var(--radius-card)',
                  background: 'var(--surface-subtle)',
                  border: '1px solid var(--border-glass)',
                }}
              >
                <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                  <Shield size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
                  <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                    OAuth 本机审批码
                  </span>
                  <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                    {snapshot.ownerConsentCode
                      ? showConsentKey
                        ? snapshot.ownerConsentCode
                        : snapshot.ownerConsentCode.length <= 8
                          ? '••••••••'
                          : `${snapshot.ownerConsentCode.slice(0, 4)}••••••••${snapshot.ownerConsentCode.slice(-4)}`
                      : '首次启动网关自动生成'}
                  </span>
                </div>
                {snapshot.ownerConsentCode && (
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                    <button
                      type="button"
                      className="icon-btn"
                      title={showConsentKey ? '隐藏' : '显示'}
                      onClick={() => setShowConsentKey((v) => !v)}
                    >
                      {showConsentKey ? <EyeOff size={13} /> : <Eye size={13} />}
                    </button>
                    <button
                      type="button"
                      className="icon-btn"
                      title="复制审批码"
                      onClick={() =>
                        void handleCopy('consent', snapshot.ownerConsentCode ?? '', '本机审批码')
                      }
                    >
                      {copiedKey === 'consent' ? (
                        <Check size={13} style={{ color: 'var(--accent-green)' }} />
                      ) : (
                        <Copy size={13} />
                      )}
                    </button>
                  </div>
                )}
              </div>

              {/* Bearer Tokens */}
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap' }}>
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <KeyRound size={13.5} style={{ color: 'var(--text-secondary)' }} />
                    <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                      静态 Bearer 令牌
                    </span>
                  </div>
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                    <input
                      type="text"
                      value={newTokenLabel}
                      onChange={(e) => setNewTokenLabel(e.target.value)}
                      placeholder="令牌备注"
                      style={{
                        width: 130,
                        height: 26,
                        padding: '0 8px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-input)',
                        border: '1px solid var(--border-glass)',
                        color: 'var(--text-primary)',
                        fontSize: 11.5,
                      }}
                    />
                    <button
                      type="button"
                      className="primary-btn"
                      disabled={busy}
                      onClick={() => void handleCreateBearer('mcp:standard')}
                      style={{ height: 26, padding: '0 10px', fontSize: 11.5, borderRadius: 'var(--radius-control)' }}
                    >
                      生成标准令牌
                    </button>
                    {snapshot.config.enableMaintToolkit && snapshot.maintAuthConfigured && (
                      <button
                        type="button"
                        className="ghost-btn"
                        disabled={busy}
                        onClick={() => void handleCreateBearer('mcp:maint')}
                        style={{ height: 26, padding: '0 10px', fontSize: 11.5, borderRadius: 'var(--radius-control)' }}
                      >
                        生成维护令牌
                      </button>
                    )}
                  </div>
                </div>

                {freshToken && (
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      gap: 8,
                      padding: '8px 10px',
                      borderRadius: 'var(--radius-control)',
                      background: 'var(--surface-chip)',
                      border: '1px solid var(--border-glass)',
                    }}
                  >
                    <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-primary)', overflow: 'hidden', textOverflow: 'ellipsis', userSelect: 'all' }}>
                      {freshToken.token}
                    </span>
                    <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4, flexShrink: 0 }}>
                      <button
                        type="button"
                        className="icon-btn"
                        title="复制"
                        onClick={() => void handleCopy('fresh', freshToken.token, '令牌')}
                      >
                        {copiedKey === 'fresh' ? (
                          <Check size={13} style={{ color: 'var(--accent-green)' }} />
                        ) : (
                          <Copy size={13} />
                        )}
                      </button>
                      <button
                        type="button"
                        className="icon-btn"
                        title="关闭"
                        onClick={() => setFreshToken(null)}
                      >
                        <X size={13} />
                      </button>
                    </div>
                  </div>
                )}

                {activeTokens.length === 0 ? (
                  <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '8px 2px' }}>
                    暂无活跃 Bearer 令牌
                  </div>
                ) : (
                  activeTokens.map((tok) => {
                    const isMaint = tok.scopes.includes('mcp:maint');
                    const open = expandedAuthId === tok.id;
                    return (
                      <div
                        key={tok.id}
                        style={{
                          borderRadius: 'var(--radius-card)',
                          background: 'var(--surface-subtle)',
                          border: '1px solid var(--border-glass)',
                          overflow: 'hidden',
                        }}
                      >
                        <div
                          onClick={() =>
                            !isMaint && setExpandedAuthId((c) => (c === tok.id ? null : tok.id))
                          }
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 8,
                            padding: '9px 12px',
                            cursor: isMaint ? 'default' : 'pointer',
                          }}
                        >
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                            <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                              {tok.label}
                            </span>
                            <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                              {tok.scopes.join(' ')}
                            </span>
                            {!isMaint && (
                              <span
                                className="mono"
                                style={{
                                  fontSize: 10.5,
                                  padding: '1px 6px',
                                  borderRadius: 'var(--radius-pill)',
                                  background: 'var(--surface-chip)',
                                  color: 'var(--text-secondary)',
                                }}
                              >
                                {tok.allowedModules.length === 0
                                  ? '全部已启模块'
                                  : `限 ${tok.allowedModules.length} 个模块`}
                              </span>
                            )}
                          </div>
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                            <button
                              type="button"
                              className="icon-btn"
                              title="轮换"
                              disabled={busy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleRotateBearer(tok.id);
                              }}
                            >
                              <RefreshCw size={12.5} />
                            </button>
                            <button
                              type="button"
                              className="icon-btn"
                              title="吊销"
                              disabled={busy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleRevokeBearer(tok.id);
                              }}
                            >
                              <Trash2 size={12.5} />
                            </button>
                            {!isMaint && (
                              <ChevronDown
                                size={13.5}
                                style={{
                                  color: 'var(--text-muted)',
                                  transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
                                  transition: 'transform 180ms ease',
                                }}
                              />
                            )}
                          </div>
                        </div>

                        {!isMaint && (
                          <div className="accordion-grid" data-open={open ? 'true' : 'false'}>
                            <div className="accordion-inner">
                              <div
                                style={{
                                  borderTop: '1px solid var(--hairline)',
                                  padding: '8px 12px',
                                  display: 'flex',
                                  flexWrap: 'wrap',
                                  gap: 6,
                                }}
                              >
                                {allModuleChoices.map((mc) => {
                                  const allowed =
                                    tok.allowedModules.length === 0 ||
                                    tok.allowedModules.includes(mc.id);
                                  return (
                                    <button
                                      key={mc.id}
                                      type="button"
                                      className="ghost-btn"
                                      onClick={() =>
                                        void handleToggleTokenModule(tok.id, tok.allowedModules, mc.id)
                                      }
                                      style={{
                                        height: 24,
                                        padding: '0 9px',
                                        borderRadius: 'var(--radius-pill)',
                                        fontSize: 11,
                                        display: 'inline-flex',
                                        alignItems: 'center',
                                        gap: 4,
                                        opacity: allowed ? 1 : 0.45,
                                        background: allowed ? 'var(--surface-chip)' : 'transparent',
                                        borderColor: allowed ? 'var(--border-strong)' : undefined,
                                      }}
                                    >
                                      {allowed && <Check size={10.5} style={{ color: 'var(--accent-green)' }} />}
                                      {mc.name}
                                    </button>
                                  );
                                })}
                              </div>
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })
                )}
              </div>

              <div className="hairline" />

              {/* OAuth Clients */}
              <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                  <span style={{ fontSize: 12.5, fontWeight: 600, color: 'var(--text-primary)' }}>
                    OAuth 2.1 客户端
                  </span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {snapshot.oauthClients.length} 个已注册
                  </span>
                </div>

                {snapshot.oauthClients.length === 0 ? (
                  <div style={{ fontSize: 12, color: 'var(--text-muted)', padding: '6px 2px' }}>
                    暂无已注册 OAuth 客户端
                  </div>
                ) : (
                  snapshot.oauthClients.map((cli) => {
                    const open = expandedAuthId === cli.clientId;
                    return (
                      <div
                        key={cli.clientId}
                        style={{
                          borderRadius: 'var(--radius-card)',
                          background: 'var(--surface-subtle)',
                          border: '1px solid var(--border-glass)',
                          overflow: 'hidden',
                        }}
                      >
                        <div
                          onClick={() =>
                            setExpandedAuthId((c) => (c === cli.clientId ? null : cli.clientId))
                          }
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            justifyContent: 'space-between',
                            gap: 8,
                            padding: '9px 12px',
                            cursor: 'pointer',
                          }}
                        >
                          <div style={{ display: 'flex', flexDirection: 'column', gap: 2, minWidth: 0 }}>
                            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                              <span style={{ fontSize: 12.5, fontWeight: 500, color: 'var(--text-primary)' }}>
                                {cli.clientName}
                              </span>
                              <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                                活跃令牌 {cli.activeAccessTokens}
                              </span>
                              {cli.allowMaint && (
                                <span
                                  className="mono"
                                  style={{
                                    fontSize: 10.5,
                                    padding: '1px 6px',
                                    borderRadius: 'var(--radius-pill)',
                                    background: 'var(--accent-amber-soft)',
                                    color: 'var(--accent-amber)',
                                  }}
                                >
                                  mcp:maint
                                </span>
                              )}
                            </div>
                            <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                              {cli.clientId}
                            </span>
                          </div>
                          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                            <button
                              type="button"
                              className="ghost-btn danger"
                              disabled={busy}
                              onClick={(e) => {
                                e.stopPropagation();
                                void handleRevokeOAuthClient(cli.clientId, true);
                              }}
                              style={{ height: 24, padding: '0 8px', fontSize: 11, borderRadius: 'var(--radius-control)' }}
                            >
                              移除
                            </button>
                            <ChevronDown
                              size={13.5}
                              style={{
                                color: 'var(--text-muted)',
                                transform: open ? 'rotate(180deg)' : 'rotate(0deg)',
                                transition: 'transform 180ms ease',
                              }}
                            />
                          </div>
                        </div>

                        <div className="accordion-grid" data-open={open ? 'true' : 'false'}>
                          <div className="accordion-inner">
                            <div
                              style={{
                                borderTop: '1px solid var(--hairline)',
                                padding: '8px 12px',
                                display: 'flex',
                                flexDirection: 'column',
                                gap: 8,
                              }}
                            >
                              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                                {allModuleChoices.map((mc) => {
                                  const allowed =
                                    cli.allowedModules.length === 0 ||
                                    cli.allowedModules.includes(mc.id);
                                  return (
                                    <button
                                      key={mc.id}
                                      type="button"
                                      className="ghost-btn"
                                      onClick={() =>
                                        void handleToggleClientModule(
                                          cli.clientId,
                                          cli.allowedModules,
                                          mc.id,
                                        )
                                      }
                                      style={{
                                        height: 24,
                                        padding: '0 9px',
                                        borderRadius: 'var(--radius-pill)',
                                        fontSize: 11,
                                        display: 'inline-flex',
                                        alignItems: 'center',
                                        gap: 4,
                                        opacity: allowed ? 1 : 0.45,
                                        background: allowed ? 'var(--surface-chip)' : 'transparent',
                                        borderColor: allowed ? 'var(--border-strong)' : undefined,
                                      }}
                                    >
                                      {allowed && <Check size={10.5} style={{ color: 'var(--accent-green)' }} />}
                                      {mc.name}
                                    </button>
                                  );
                                })}
                              </div>
                              {snapshot.maintAuthConfigured && (
                                <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
                                  <span style={{ fontSize: 11.5, color: 'var(--text-secondary)' }}>
                                    允许申请维护权限（mcp:maint）
                                  </span>
                                  <ToggleSwitch
                                    checked={cli.allowMaint}
                                    label="允许维护白名单"
                                    onToggle={() =>
                                      void handleToggleClientMaint(
                                        cli.clientId,
                                        cli.allowedModules,
                                        !cli.allowMaint,
                                      )
                                    }
                                  />
                                </div>
                              )}
                            </div>
                          </div>
                        </div>
                      </div>
                    );
                  })
                )}
              </div>
            </>
          )}
        </div>

        {/* Footer */}
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'space-between',
            paddingTop: 6,
            borderTop: '1px solid var(--hairline)',
          }}
        >
          <span
            style={{
              display: 'inline-flex',
              alignItems: 'center',
              gap: 5,
              fontSize: 11.5,
              color: 'var(--text-muted)',
            }}
          >
            <Lock size={12} />
            Deny-by-default
          </span>
          <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
            OAuth 2.1 + PKCE · Modular Hub
          </span>
        </div>
      </div>

      {/* Add / Edit External Module Modal (portaled to document.body to stay free of transforms/grid) */}
      {modalPresence.present &&
        typeof document !== 'undefined' &&
        createPortal(
          <div
            className="backdrop-in"
            data-closing={modalPresence.closing || undefined}
            onClick={() => setModalOpen(false)}
            style={{
              position: 'fixed',
              inset: 0,
              zIndex: 'var(--z-modal)',
              background: 'var(--backdrop-scrim)',
              display: 'flex',
              alignItems: 'center',
              justifyContent: 'center',
              padding: 20,
            }}
          >
            <div
              className="glass-island-strong modal-pop"
              data-closing={modalPresence.closing || undefined}
              role="dialog"
              aria-modal="true"
              onClick={(e) => e.stopPropagation()}
              style={{
                width: '100%',
                maxWidth: 520,
                maxHeight: '86vh',
                borderRadius: 'var(--radius-island)',
                padding: 18,
                display: 'flex',
                flexDirection: 'column',
                gap: 12,
                overflow: 'hidden',
              }}
            >
            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between' }}>
              <span style={{ fontSize: 14, fontWeight: 600, color: 'var(--text-primary)' }}>
                {modDraft.editingId ? `编辑模块 · ${modDraft.editingId}` : '添加外部 MCP 模块'}
              </span>
              <button type="button" className="icon-btn" onClick={() => setModalOpen(false)}>
                <X size={15} />
              </button>
            </div>

            {!modDraft.editingId && (
              <div className="segmented" style={{ alignSelf: 'flex-start' }}>
                <button
                  type="button"
                  className={`segmented-btn${modalMode === 'stdio' ? ' active' : ''}`}
                  onClick={() => {
                    setModalMode('stdio');
                    setModalError(null);
                  }}
                  style={{ fontSize: 11.5, padding: '4px 10px', display: 'inline-flex', alignItems: 'center', gap: 5 }}
                >
                  <Terminal size={12} />
                  Stdio 子进程
                </button>
                <button
                  type="button"
                  className={`segmented-btn${modalMode === 'http' ? ' active' : ''}`}
                  onClick={() => {
                    setModalMode('http');
                    setModalError(null);
                  }}
                  style={{ fontSize: 11.5, padding: '4px 10px', display: 'inline-flex', alignItems: 'center', gap: 5 }}
                >
                  <Plug size={12} />
                  本地 HTTP
                </button>
                <button
                  type="button"
                  className={`segmented-btn${modalMode === 'json' ? ' active' : ''}`}
                  onClick={() => {
                    setModalMode('json');
                    setModalError(null);
                  }}
                  style={{ fontSize: 11.5, padding: '4px 10px' }}
                >
                  粘贴 JSON
                </button>
              </div>
            )}

            <div style={{ flex: 1, minHeight: 0, overflowY: 'auto', display: 'flex', flexDirection: 'column', gap: 10 }}>
              {modalMode === 'json' ? (
                <textarea
                  value={jsonInput}
                  onChange={(e) => setJsonInput(e.target.value)}
                  rows={10}
                  placeholder={`{\n  "mcpServers": {\n    "blender": {\n      "command": "uvx",\n      "args": ["blender-mcp"]\n    }\n  }\n}`}
                  className="mono"
                  style={{
                    width: '100%',
                    padding: 10,
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--surface-input)',
                    border: '1px solid var(--border-glass)',
                    color: 'var(--text-primary)',
                    fontSize: 12,
                    resize: 'vertical',
                  }}
                />
              ) : (
                <>
                  <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 10 }}>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                      模块 ID
                      <input
                        type="text"
                        disabled={Boolean(modDraft.editingId)}
                        value={modDraft.id}
                        onChange={(e) => setModDraft((d) => ({ ...d, id: e.target.value }))}
                        placeholder="blender / unity / windows"
                        className="mono"
                        style={{
                          height: 32,
                          padding: '0 10px',
                          borderRadius: 'var(--radius-control)',
                          background: 'var(--surface-input)',
                          border: '1px solid var(--border-glass)',
                          color: 'var(--text-primary)',
                          fontSize: 12,
                        }}
                      />
                    </label>
                    <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                      显示名称
                      <input
                        type="text"
                        value={modDraft.name}
                        onChange={(e) => setModDraft((d) => ({ ...d, name: e.target.value }))}
                        placeholder="Blender MCP"
                        style={{
                          height: 32,
                          padding: '0 10px',
                          borderRadius: 'var(--radius-control)',
                          background: 'var(--surface-input)',
                          border: '1px solid var(--border-glass)',
                          color: 'var(--text-primary)',
                          fontSize: 12,
                        }}
                      />
                    </label>
                  </div>

                  {modalMode === 'stdio' ? (
                    <>
                      <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                        启动命令（command）
                        <input
                          type="text"
                          value={modDraft.command}
                          onChange={(e) => setModDraft((d) => ({ ...d, command: e.target.value }))}
                          placeholder="uvx / npx / node / python"
                          className="mono"
                          style={{
                            height: 32,
                            padding: '0 10px',
                            borderRadius: 'var(--radius-control)',
                            background: 'var(--surface-input)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--text-primary)',
                            fontSize: 12,
                          }}
                        />
                      </label>
                      <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                        参数（空格分隔或每行一个）
                        <textarea
                          rows={2}
                          value={modDraft.argsText}
                          onChange={(e) => setModDraft((d) => ({ ...d, argsText: e.target.value }))}
                          placeholder="blender-mcp"
                          className="mono"
                          style={{
                            padding: 8,
                            borderRadius: 'var(--radius-control)',
                            background: 'var(--surface-input)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--text-primary)',
                            fontSize: 12,
                            resize: 'vertical',
                          }}
                        />
                      </label>
                      <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 10 }}>
                        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          工作目录（可选）
                          <input
                            type="text"
                            value={modDraft.cwd}
                            onChange={(e) => setModDraft((d) => ({ ...d, cwd: e.target.value }))}
                            className="mono"
                            style={{
                              height: 32,
                              padding: '0 10px',
                              borderRadius: 'var(--radius-control)',
                              background: 'var(--surface-input)',
                              border: '1px solid var(--border-glass)',
                              color: 'var(--text-primary)',
                              fontSize: 12,
                            }}
                          />
                        </label>
                        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          工具前缀（可选）
                          <input
                            type="text"
                            value={modDraft.toolPrefix}
                            onChange={(e) => setModDraft((d) => ({ ...d, toolPrefix: e.target.value }))}
                            placeholder={modDraft.id ? `${modDraft.id}__` : 'module__'}
                            className="mono"
                            style={{
                              height: 32,
                              padding: '0 10px',
                              borderRadius: 'var(--radius-control)',
                              background: 'var(--surface-input)',
                              border: '1px solid var(--border-glass)',
                              color: 'var(--text-primary)',
                              fontSize: 12,
                            }}
                          />
                        </label>
                      </div>
                      <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                        环境变量（KEY=VALUE，每行一条，可选）
                        <textarea
                          rows={2}
                          value={modDraft.envText}
                          onChange={(e) => setModDraft((d) => ({ ...d, envText: e.target.value }))}
                          className="mono"
                          style={{
                            padding: 8,
                            borderRadius: 'var(--radius-control)',
                            background: 'var(--surface-input)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--text-primary)',
                            fontSize: 12,
                            resize: 'vertical',
                          }}
                        />
                      </label>
                    </>
                  ) : (
                    <>
                      <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                        本机回环 URL
                        <input
                          type="text"
                          value={modDraft.url}
                          onChange={(e) => setModDraft((d) => ({ ...d, url: e.target.value }))}
                          placeholder="http://127.0.0.1:8080/mcp"
                          className="mono"
                          style={{
                            height: 32,
                            padding: '0 10px',
                            borderRadius: 'var(--radius-control)',
                            background: 'var(--surface-input)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--text-primary)',
                            fontSize: 12,
                          }}
                        />
                      </label>
                      <div style={{ display: 'grid', gridTemplateColumns: '1fr 120px', gap: 10 }}>
                        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          工具前缀（可选）
                          <input
                            type="text"
                            value={modDraft.toolPrefix}
                            onChange={(e) => setModDraft((d) => ({ ...d, toolPrefix: e.target.value }))}
                            placeholder={modDraft.id ? `${modDraft.id}__` : 'module__'}
                            className="mono"
                            style={{
                              height: 32,
                              padding: '0 10px',
                              borderRadius: 'var(--radius-control)',
                              background: 'var(--surface-input)',
                              border: '1px solid var(--border-glass)',
                              color: 'var(--text-primary)',
                              fontSize: 12,
                            }}
                          />
                        </label>
                        <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                          超时 (ms)
                          <input
                            type="text"
                            inputMode="numeric"
                            value={modDraft.timeoutMs}
                            onChange={(e) => setModDraft((d) => ({ ...d, timeoutMs: e.target.value.replace(/\D/g, '') }))}
                            className="mono"
                            style={{
                              height: 32,
                              padding: '0 10px',
                              borderRadius: 'var(--radius-control)',
                              background: 'var(--surface-input)',
                              border: '1px solid var(--border-glass)',
                              color: 'var(--text-primary)',
                              fontSize: 12,
                            }}
                          />
                        </label>
                      </div>
                      <label style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 11.5, color: 'var(--text-secondary)' }}>
                        请求头（Key: Value，每行一条，可选）
                        <textarea
                          rows={2}
                          value={modDraft.headersText}
                          onChange={(e) => setModDraft((d) => ({ ...d, headersText: e.target.value }))}
                          className="mono"
                          style={{
                            padding: 8,
                            borderRadius: 'var(--radius-control)',
                            background: 'var(--surface-input)',
                            border: '1px solid var(--border-glass)',
                            color: 'var(--text-primary)',
                            fontSize: 12,
                            resize: 'vertical',
                          }}
                        />
                      </label>
                    </>
                  )}

                  {modalProbeRes?.ok && (
                    <div
                      style={{
                        padding: '8px 10px',
                        borderRadius: 'var(--radius-control)',
                        background: 'var(--surface-subtle)',
                        border: '1px solid var(--border-glass)',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 4,
                      }}
                    >
                      <span className="mono" style={{ fontSize: 11.5, color: 'var(--accent-green)' }}>
                        探测成功 · {modalProbeRes.tools.length} 个工具（{modalProbeRes.latencyMs}ms）
                      </span>
                      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 4 }}>
                        {modalProbeRes.tools.slice(0, 12).map((t) => (
                          <span
                            key={t.rawName}
                            className="mono"
                            style={{
                              fontSize: 10.5,
                              padding: '1px 6px',
                              borderRadius: 'var(--radius-pill)',
                              background: 'var(--surface-chip)',
                              color: 'var(--text-secondary)',
                            }}
                          >
                            {t.rawName}
                          </span>
                        ))}
                        {modalProbeRes.tools.length > 12 && (
                          <span className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)' }}>
                            +{modalProbeRes.tools.length - 12}
                          </span>
                        )}
                      </div>
                    </div>
                  )}
                </>
              )}

              {modalError && (
                <div
                  style={{
                    padding: '7px 10px',
                    borderRadius: 'var(--radius-control)',
                    background: 'var(--accent-red-bg)',
                    border: '1px solid var(--accent-red-border)',
                    color: 'var(--text-danger-soft)',
                    fontSize: 12,
                  }}
                >
                  {modalError}
                </div>
              )}
            </div>

            <div style={{ display: 'flex', alignItems: 'center', justifyContent: 'space-between', paddingTop: 6, borderTop: '1px solid var(--hairline)' }}>
              <div>
                {modalMode !== 'json' && (
                  <button
                    type="button"
                    className="ghost-btn"
                    disabled={modalProbing}
                    onClick={() => void handleModalProbe()}
                    style={{
                      height: 30,
                      padding: '0 10px',
                      borderRadius: 'var(--radius-control)',
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 5,
                      fontSize: 12,
                    }}
                  >
                    <Wrench size={12.5} className={modalProbing ? 'spin-icon' : undefined} />
                    探测工具
                  </button>
                )}
              </div>
              <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => setModalOpen(false)}
                  style={{ height: 30, padding: '0 12px', borderRadius: 'var(--radius-control)', fontSize: 12 }}
                >
                  取消
                </button>
                <button
                  type="button"
                  className="primary-btn"
                  onClick={handleSaveModal}
                  style={{ height: 30, padding: '0 14px', borderRadius: 'var(--radius-control)', fontSize: 12 }}
                >
                  {modalMode === 'json' ? '解析导入' : '保存到草稿'}
                </button>
              </div>
            </div>
          </div>
          </div>,
          document.body,
        )}
    </>
  );
}
