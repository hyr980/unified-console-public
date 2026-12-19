import { requestBackend, requestExtension } from './client';

export interface FirewallStatus {
  checked: boolean;
  allowed: boolean;
  program: string;
  hint: string;
}

export interface ExtensionDetail {
  id: string;
  name: string;
  version?: string;
  description?: string;
  installed: boolean;
  running: boolean;
  ready: boolean;
  port: number;
  defaultPort: number;
  portFallback: boolean;
  pid?: number | null;
  startedAt?: string | null;
  workspacePath: string;
  dataPath: string;
  modelsPath: string;
  workersPath: string;
  lanAddress?: string | null;
  lanEnabled: boolean;
  lastError?: string | null;
  firewall?: FirewallStatus;
}

export interface GardenSwitches {
  speechInput: boolean;
  speechOutput: boolean;
  motion: boolean;
  concurrencyMode: boolean;
  vrMode: boolean;
  randomWake: boolean;
  lanEnabled: boolean;
  hearingRouting: boolean;
}

export interface GardenModelStatus {
  role: string;
  switch: boolean;
  configured: boolean;
  available: boolean;
  /** 2026-12-17：已拉起的并行车道（0=主套；1=并发第二套生成核，懒拉起） */
  lanes?: number[];
}

export interface GardenPresenceEntry {
  characterId: string;
  state: 'present' | 'calling' | 'absent';
}

export interface GardenSceneSummary {
  sceneRunId: string;
  sceneSeq: number;
  presentCharacters: string[];
  activeSlots: number;
  pendingCommands: number;
  brakeCount: number;
  brakeLatched: boolean;
  speechQueue: number;
  playing?: string | null;
  spatialAuthority: 'sandbox' | 'vr';
  presence: GardenPresenceEntry[];
}

export interface GardenStatusResponse {
  ok: boolean;
  service: string;
  switches: GardenSwitches;
  presentAiCount: number;
  activeSlots: number;
  slotReason: string;
  workspacePath: string;
  models: GardenModelStatus[];
  scenes: GardenSceneSummary[];
  activeSceneRunId: string | null;
  godView: { buffered: number; nextSeq: number };
  lan: { enabled: boolean; boundClients: number; listenHint: string };
  /** 成员卡 agentId → Unity 模型名映射（后端 members.json，零硬编码；缺省为空对象） */
  modelNames?: Record<string, string>;
}

/** GET/POST /v1/config/members 回包：成员卡 agentId → Unity 模型名动态映射。 */
export interface GardenMembersConfigResponse {
  ok: boolean;
  members: Record<string, string>;
  file?: string;
  error?: string;
}

export interface GardenVec3 {
  x: number;
  y: number;
  z: number;
}

export interface GardenRect {
  minX: number;
  maxX: number;
  minZ: number;
  maxZ: number;
}

export interface GardenSeatSpot {
  seatId: string;
  name?: string;
  position: GardenVec3;
  yaw: number;
  kind: 'normal' | 'card_table';
}

export interface GardenZone {
  id: string;
  name: string;
  kind: string;
  rect: GardenRect;
  polygon?: Array<[number, number]>;
}

export interface GardenNavMesh {
  source?: string;
  vertices: Array<[number, number]>;
  triangles: Array<[number, number, number]>;
}

export interface GardenSpot {
  spotId: string;
  name: string;
  place: string;
  kind: string;
  position: GardenVec3;
  lookAt: GardenVec3;
  yaw: number;
}

export interface GardenSceneMap {
  source: 'builtin' | 'file';
  bounds: { minX: number; maxX: number; minZ: number; maxZ: number; gridStepM: number };
  walkable: GardenRect[];
  obstacles: GardenRect[];
  landmarks: Array<{ name: string; position: GardenVec3 }>;
  seats: GardenSeatSpot[];
  /** 地标交互站位（2026-12-19 加）：每个地标多个方向，全部落在 NavMesh 内。 */
  spots?: GardenSpot[];
  board?: GardenRect | null;
  islandPolygon?: Array<[number, number]>;
  walkablePolygon?: Array<[number, number]>;
  zones?: GardenZone[];
  paths?: Array<[number, number, number]>;
  trees?: Array<[number, number, number]>;
  bushes?: Array<[number, number, number]>;
  rocks?: Array<[number, number, number]>;
  lights?: Array<[number, number]>;
  benches?: Array<Array<[number, number]>>;
  /** Unity NavMesh 真实可走面三角网格（2026-12-19 加，正本，带真实的洞） */
  navMesh?: GardenNavMesh | null;
}

export interface GardenTransform {
  position: GardenVec3;
  yaw: number;
}

export interface GardenCharacterSnapshot {
  characterId: string;
  present: boolean;
  transform: GardenTransform;
  posture: 'standing' | 'sitting' | 'walking';
  seatId?: string | null;
  playingReplyId?: string | null;
}

export interface GardenSceneSnapshot {
  sceneSeq: number;
  player: GardenTransform;
  characters: GardenCharacterSnapshot[];
}

export interface CardSeatView {
  seatId: string;
  characterId?: string | null;
  cardsLeft: number;
  isLandlord: boolean;
  isTurn: boolean;
  passed: boolean;
}

export interface CardPlayView {
  by: string;
  cards: string[];
  pattern: string;
  isBomb: boolean;
}

export interface CardBidView {
  by: string;
  action: string;
}

export interface CardSettleView {
  landlordWon: boolean;
  scores: Record<string, number>;
  multiplier: number;
}

export interface CardTableView {
  sceneRunId: string;
  phase: 'waiting' | 'bidding' | 'playing' | 'settled';
  seats: CardSeatView[];
  landlord?: string | null;
  turn?: string | null;
  bottomCardsRevealed: boolean;
  bottomCards: string[];
  hand: string[];
  lastPlay?: CardPlayView | null;
  bidHistory: CardBidView[];
  multiplier: number;
  lastSettle?: CardSettleView | null;
  tableOwner: 'sandbox2d' | 'vr';
  myTurnDeadlineMs?: number | null;
}

export interface GardenBindingInfo {
  agentId: string;
  sessionId: string;
  workspace?: string;
  host?: string;
}

export interface SandboxStateResponse {
  ok: boolean;
  activeSceneRunId: string | null;
  spatialAuthority: 'sandbox' | 'vr' | null;
  map: GardenSceneMap;
  snapshot: GardenSceneSnapshot | null;
  presence: GardenPresenceEntry[];
  seatOccupants: Record<string, string>;
  board: {
    summary: string;
    svg: string;
    hasImage: boolean;
    /** 调用方上传的可选预览位图是否存在（hasImage 的别名）。 */
    hasPreviewImage?: boolean;
    /** 服务端是否已把 SVG 渲染成 Unity 贴图（2026-12-19 加）。 */
    hasTexture?: boolean;
    image?: { data: string; mimeType: string } | null;
  };
  cards: CardTableView | null;
  gardenBindings: GardenBindingInfo[];
}

export interface VoiceFileEntry {
  voiceId: string;
  mode: 'builtin' | 'custom';
  path: string;
  bytes?: number;
}

export interface VoiceConfig {
  mode: 'builtin' | 'custom';
  voiceId: string;
  speed: number;
  volume: number;
}

export interface VoiceResolvedEntry {
  characterId: string;
  resolvedVoiceId: string;
  resolvedMode: 'builtin' | 'custom';
  fellBack: boolean;
  fallbackReason?: string | null;
}

export interface GardenVoicesResponse {
  ok: boolean;
  voices: VoiceFileEntry[];
  configs: Record<string, VoiceConfig>;
  resolved: VoiceResolvedEntry[];
  builtinDir: string;
  customDir: string;
  supportedExtensions: string[];
}

export interface GodEventItem {
  seq: number;
  time: string;
  kind: string;
  summary: string;
  data?: Record<string, unknown>;
  detail?: Record<string, unknown>;
}

const EXT_ID = 'vr-garden';

export async function fetchExtensionDetail(): Promise<{ ok: boolean; detail: ExtensionDetail | null; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; extensions?: ExtensionDetail[] }>('control', '/extensions', {
    timeoutMs: 8000,
  });
  if (!res.ok || !res.data || !Array.isArray(res.data.extensions)) {
    return { ok: false, detail: null, error: res.error ?? '无法读取扩展详情' };
  }
  const found = res.data.extensions.find((e) => e.id === EXT_ID) ?? null;
  return { ok: true, detail: found };
}

export async function controlGardenExtension(
  action: 'start' | 'stop' | 'restart',
): Promise<{ ok: boolean; port?: number; error?: string }> {
  const res = await requestBackend<{ ok?: boolean; port?: number; error?: string }>(
    'control',
    `/extensions/${EXT_ID}/${action}`,
    { method: 'POST', timeoutMs: 22000, withInternalToken: true },
  );
  return {
    ok: res.ok && res.data?.ok !== false,
    port: res.data?.port,
    error: res.data?.error ?? res.error ?? undefined,
  };
}

export async function fetchGardenStatus() {
  return requestExtension<GardenStatusResponse>(EXT_ID, '/v1/status', { timeoutMs: 3500 });
}

export async function fetchSandboxState() {
  return requestExtension<SandboxStateResponse>(EXT_ID, '/v1/sandbox/state', { timeoutMs: 3500 });
}

export async function patchGardenSwitches(patch: Partial<GardenSwitches>) {
  return requestExtension<{ ok: boolean; switches: GardenSwitches; locked?: string[]; note?: string }>(
    EXT_ID,
    '/v1/config/switches',
    { method: 'POST', body: patch, timeoutMs: 5000 },
  );
}

export async function fetchGardenVoices() {
  return requestExtension<GardenVoicesResponse>(EXT_ID, '/v1/config/voices', { timeoutMs: 4000 });
}

/** 读取成员卡 ↔ Unity 模型名动态映射（GET /v1/config/members）。 */
export async function fetchGardenMembers() {
  return requestExtension<GardenMembersConfigResponse>(EXT_ID, '/v1/config/members', { timeoutMs: 4000 });
}

/**
 * 写入成员卡 ↔ Unity 模型名动态映射（POST /v1/config/members）。
 * 传 patch 做局部更新（空串=解除该成员的绑定）；传 members 做整体替换。
 */
export async function saveGardenMembers(body: {
  members?: Record<string, string>;
  patch?: Record<string, string>;
}) {
  return requestExtension<GardenMembersConfigResponse>(EXT_ID, '/v1/config/members', {
    method: 'POST',
    body,
    timeoutMs: 5000,
  });
}

export async function saveGardenVoice(characterId: string, config: VoiceConfig) {
  return requestExtension<{
    ok: boolean;
    characterId: string;
    applied: VoiceConfig;
    resolvedVoiceId: string;
    fellBack: boolean;
    fallbackReason?: string | null;
  }>(EXT_ID, '/v1/config/voices', {
    method: 'POST',
    body: { characterId, config },
    timeoutMs: 5000,
  });
}

export async function connectGardenScene(player?: GardenTransform, sceneRunId?: string) {
  return requestExtension<{ sceneRunId: string; resumed: boolean; snapshot: GardenSceneSnapshot }>(
    EXT_ID,
    '/v1/scene/connect',
    {
      method: 'POST',
      body: {
        ...(sceneRunId ? { sceneRunId } : {}),
        player: player ?? { position: { x: -2.0, y: 0, z: 14.0 }, yaw: 180 },
      },
      timeoutMs: 5000,
    },
  );
}

export async function disconnectGardenScene(sceneRunId?: string) {
  return requestExtension<{ ok: boolean }>(EXT_ID, '/v1/scene/disconnect', {
    method: 'POST',
    body: sceneRunId ? { sceneRunId } : {},
    timeoutMs: 5000,
  });
}

export async function callGardenMember(characterId: string, sceneRunId?: string) {
  return requestExtension<{
    sceneRunId: string;
    characterId: string;
    state: 'present' | 'calling' | 'absent';
    woken: boolean;
    via?: string | null;
    timeoutMs: number;
    detail: string;
  }>(EXT_ID, '/v1/scene/call', {
    method: 'POST',
    body: { characterId, ...(sceneRunId ? { sceneRunId } : {}) },
    timeoutMs: 12000,
  });
}

export async function updateSandboxPresence(req: {
  characterId: string;
  present: boolean;
  position?: [number, number];
  /** 2026-12-16：可选朝向（度，绕 Y）；默认品字落点带 180（面向园内）。 */
  yaw?: number;
  playerPosition?: [number, number];
  posture?: 'standing' | 'sitting' | 'walking';
  sceneRunId?: string;
}) {
  return requestExtension<{ ok: boolean; sceneRunId: string }>(EXT_ID, '/v1/debug/presence', {
    method: 'POST',
    body: req,
    timeoutMs: 5000,
  });
}

export async function sendGardenPlayerSpeech(req: {
  text: string;
  position?: [number, number];
  sceneRunId?: string;
}) {
  return requestExtension<{ ok: boolean }>(EXT_ID, '/v1/debug/player-speech', {
    method: 'POST',
    body: req,
    timeoutMs: 12000,
  });
}

export async function fetchGardenEvents(after = 0, limit = 120) {
  return requestExtension<{ ok: boolean; events: GodEventItem[]; nextSeq: number }>(
    EXT_ID,
    `/v1/debug/events?after=${after}&limit=${limit}`,
    { timeoutMs: 4000 },
  );
}

export async function writeGardenAction(req: {
  characterId: string;
  requestId: string;
  moveTo?: GardenVec3;
  interaction?:
    | { op: 'sit'; seatId: string }
    | { op: 'stand' }
    | { op: 'enter' }
    | { op: 'leave' }
    | { op: 'touch'; target: string };
  board?: { svg: string; summary?: string };
  cardAction?:
    | { op: 'bid' }
    | { op: 'rob' }
    | { op: 'pass_bid' }
    | { op: 'play'; cards: string[] }
    | { op: 'pass' };
}) {
  return requestExtension<{ replyId: string; accepted: Array<{ requestId: string; what: string }> }>(
    EXT_ID,
    '/v1/write',
    {
      method: 'POST',
      body: req,
      timeoutMs: 8000,
    },
  );
}
