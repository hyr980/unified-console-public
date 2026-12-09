export type NavPage = 'office' | 'memory' | 'media' | 'logs' | 'settings' | 'git';

export type ServiceId = 'control' | 'office' | 'memory' | 'bili' | 'douyin' | 'git';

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
  /**
   * ⚠️ 2026-12-09 修：字段名对齐后端真实配置键。
   * 原先是 `dmWatch` / `subtitleRead` / `publicWrite` 三个自造名，写的时候发
   * `{switches:{dmWatch,subtitle,write}}` —— 后端 settings.rs 只认六个顶层布尔键
   * （enabled/recommend/search/watch/im/login），`switches` 是未知键 ⇒ 直接 ok:false。
   * 也就是说这三个开关**从来没存成功过**；读的时候靠 client.ts 里一串兜底才凑出值。
   * `publicWrite`（对外回复与评论）后端根本没有这个能力（console-bili 全库零命中），
   * 是个给不存在的能力做的 UI —— 已删掉，真要加得先定权限模型，不该是个随手开关。
   */
  bili: {
    loggedIn: boolean;
    nick: string;
    uid: string;
    /** B 站总开关：关掉后除 status 外全部不可用 */
    enabled: boolean;
    /** 刷首页推荐（耗风控额度最多） */
    recommend: boolean;
    /** 搜索视频 */
    search: boolean;
    /** 看视频：详情/字幕/评论/弹幕/抽帧（只读） */
    watch: boolean;
    /** 读私信（只读；不会替你把消息标成已读） */
    im: boolean;
    /** 扫码登录：重新登录同一个 B 站号 */
    login: boolean;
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

// ── Git 板块（2026-12-09，第一版只读）──────────────────────────────────────

export interface GitRepo {
  path: string;
  name: string;
  isRepo: boolean;
  /** origin 的原始 URL（没有就是 null） */
  origin: string | null;
  /** 归一化后的 URL —— 判断「本地库」和「远端库」是不是同一个用这个 */
  originNormalized: string | null;
}

export interface GitCommit {
  sha: string;
  short: string;
  parents: string[];
  author: string;
  authorEmail: string;
  date: string;
  subject: string;
}

export interface GitBranch {
  ref: string;
  name: string;
  head: string;
  remote: boolean;
}

export interface GitGraph {
  repo: string;
  commits: GitCommit[];
  branches: GitBranch[];
  origin: string | null;
  originNormalized: string | null;
}

export interface GitStatusEntry {
  path: string;
  oldPath: string | null;
  status?: string;
}

export interface GitStatus {
  branch: string;
  upstream: string | null;
  ahead: number;
  behind: number;
  staged: GitStatusEntry[];
  unstaged: GitStatusEntry[];
  untracked: GitStatusEntry[];
  dirty: boolean;
}

export interface GitShow {
  sha: string;
  short: string;
  author: string;
  authorEmail: string;
  date: string;
  subject: string;
  body: string;
  patch: string;
  /** ⚠️ 超 maxBytes 会截断；true 表示这不是完整内容 */
  truncated: boolean;
  totalBytes: number;
}

export interface GitScanResult {
  repos: Array<{ path: string; name: string }>;
  count: number;
  /** ⚠️ 扫到上限时为 true —— 不是「扫完了」 */
  truncated: boolean;
  root: string;
}

/**
 * 设置页可改的端口。
 *
 * ⚠️ 2026-12-09：故意**不含 git**。Git 板块第一版默认不启（`CONSOLE_ENABLE_GIT=1` 才启），
 * 端口由环境变量 `GIT_PORT` 定，不该出现在设置页让用户手改 ——
 * 所以这里不用 `Record<ServiceId, number>`（那会把 git 一起拉进来）。
 */
export type ConfigurablePort = 'control' | 'office' | 'memory' | 'bili' | 'douyin';

export interface AppSettings {
  address: string;
  theme: 'dark' | 'light' | 'system';
  minimizeToTray: boolean;
  closingReminder: boolean;
  debugMode: boolean;
  ports: Record<ConfigurablePort, number>;
  mcpAliveMin: number;
  dataRoot: string;
  dotWake: DotWakeSettings;
}
