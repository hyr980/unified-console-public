export type NavPage = 'office' | 'memory' | 'media' | 'logs' | 'settings';

export type ServiceId = 'control' | 'office' | 'memory' | 'bili' | 'douyin';

export interface ServiceStatusItem {
  id: ServiceId;
  label: string;
  phase: 'ready' | 'starting' | 'stopped' | 'error';
  port: number;
  pid?: number | null;
}

export interface AgentMood {
  valence: number;
  arousal: number;
  dominance: number;
  intensity?: number;
  ageMinutes?: number;
  label: string;
  moodLabel?: string;
  cause?: string;
  empty?: boolean;
}

export interface OfficeMember {
  id: string;
  name: string;
  short: string;
  avatarUrl?: string;
  online: boolean;
  busy?: boolean;
  workspace: string;
  sessionId: string;
  mood: AgentMood;
}

export interface AgentWorkspaceSession {
  sessionId: string;
  title: string;
  createdAt: number;
  updatedAt: number;
}

export interface AgentWorkspaceGroup {
  path: string;
  name: string;
  updatedAt: number;
  sessions: AgentWorkspaceSession[];
}

export interface OfficeImageAttachment {
  path: string;
  name: string;
  dataUrl?: string;
}

export interface MemberProfileEntry {
  avatarDataUrl?: string;
  nick?: string;
}

export type MemberProfileMap = Record<string, MemberProfileEntry>;

export interface OfficeMessage {
  seq: number;
  id: string;
  source: string;
  sourceName: string;
  to: string[];
  type: 'chat.message' | 'task.assign' | 'task.status' | 'task.ack';
  text: string;
  images?: OfficeImageAttachment[];
  time: string;
  isBoss?: boolean;
}

export interface OfficeTask {
  id: string;
  title: string;
  owner: string;
  assignee: string;
  status: 'running' | 'done' | 'cancelled' | 'blocked';
  updatedAt: string;
}

export interface OfficeAlert {
  subId: string;
  agent: string;
  reason: string;
  time: string;
}

export interface MemoryAttachment {
  name: string;
  path: string;
  size: string;
}

export interface GraphMemoryNode {
  id: number;
  title: string;
  category: string;
  date: string;
  heat: number;
  tier: 'hot' | 'cold';
  x: number;
  y: number;
  /** 3D 向量投影的 z 坐标（仅 dim=3 接口返回，绝不凭空随机生成）。 */
  z?: number;
  cluster: number;
  markdown: string;
  attachments: MemoryAttachment[];
  /**
   * 条目状态。`active` 之外（`archived`/`retired`/`superseded`）表示已经沉降进遗忘区。
   *
   * ⚠️ 图谱默认把遗忘区也画出来（用户要求"连沉降的也要显示"），
   *    所以要靠这个字段在渲染时区分颜色，否则看起来和正常条目一样。
   */
  status?: string;
  /**
   * 坐标是否已经是**权威布局**（由后端 PCA 算出），渲染层不该再跑力导向重排。
   *
   * ⚠️ 2026-12-08 加：后端把真实的 512 维向量投影到二维之后，
   *    渲染层那套斥力/弹簧/重力会把算好的位置重新揉成一团
   *    （实测：后端 x sd=0.186 分布良好，画出来却是个均匀的球）。
   *    有向量布局时必须锁住坐标，否则"算得准"完全白费。
   */
  layoutLocked?: boolean;
}

export interface GraphMemoryEdge {
  src: number;
  dst: number;
  kind: 'semantic' | 'same_incident' | 'same_cluster' | 'abstract_of';
  weight: number;
}

export type VectorGraphMode = '2d' | '3d';

export interface PermanentMemo {
  id: number;
  topic: string;
  content: string;
  owner: string;
  updatedAt: string;
  locked?: boolean;
  source?: string;
  countsAgainstBudget?: boolean;
  /**
   * ⚠️ 2026-12-09 新增：跨桶唯一键 = `${owner}:${id}`。
   * user 桶和 agent 桶的 id 各自从 1 起（实测 user 1~21、agent 239~255，当前没撞，
   * 但这是运气不是设计）—— 两个桶的条目放在同一个数组里时，用裸 id 当 React key /
   * memoOverrides 键 / historyMemoId 会撞号，可能把 A 桶的内容显示到 B 桶条目上。
   * 凡是「按条目唯一」的地方都用 uid，不要用 id。
   */
  uid: string;
}

export type PoolKind = 'pitfall' | 'work' | 'fact' | 'todo' | 'rule' | 'said';

export interface PoolMemoryItem {
  id: number;
  authorId: string;
  authorName: string;
  workspace: string;
  kind: PoolKind;
  tier: 'buffer' | 'dynamic';
  heat: number; // 0..100
  hits: number;
  time: string;
  ts: number;
  text: string;
}

export interface HandoverItem {
  id: number;
  title: string;
  workspace: string;
  category: string;
  authorId: string;
  authorName: string;
  date: string;
  ts: number;
  summary: string;
}

export interface MemoryRuntimeMetrics {
  totalHours: number;
  sessionMs: number;
  effectiveHours: number;
  bufferTotal: number;
  sinkPct: number;
  refineNoteCount: number;
}

export interface MediaState {
  bili: {
    loggedIn: boolean;
    nick: string;
    uid: string;
    dmWatch: boolean;
    subtitleRead: boolean;
    publicWrite: boolean;
  };
  douyin: {
    isolatedEnabled: boolean;
    authorized: boolean;
    nick: string;
    switches: {
      enabled: boolean;
      login: boolean;
      read: boolean;
      write: boolean;
      avatar: boolean;
    };
  };
}

export interface LogEntry {
  seq: number;
  ts: string;
  service: ServiceId;
  level: 'INFO' | 'WARN' | 'ERROR';
  message: string;
  meta?: Record<string, unknown>;
}

export interface DotWakeSettings {
  enabled: boolean;
  from: string;
  to: string;
  clientId: string;
  clientSecret: string;
  refreshToken: string;
}

export interface AppSettings {
  address: string;
  theme: 'dark' | 'light' | 'system';
  minimizeToTray: boolean;
  closingReminder: boolean;
  debugMode: boolean;
  ports: Record<ServiceId, number>;
  mcpAliveMin: number;
  dataRoot: string;
  dotWake: DotWakeSettings;
}
