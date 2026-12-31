export type NavPage = 'office' | 'memory' | 'media' | 'browser' | 'tunnel' | 'usage' | 'logs' | 'settings' | 'git' | 'vr-garden';

export type ServiceId = 'control' | 'office' | 'memory' | 'media' | 'git' | 'vr-garden' | 'tunnel';

export interface ServiceStatusItem {
  id: ServiceId;
  label: string;
  phase: 'ready' | 'starting' | 'stopped' | 'error';
  port: number;
  portText?: string;
  statusLabel?: string;
  pid?: number | null;
  enabled?: boolean;
  isExtension?: boolean;
}

export interface ExtensionSummary {
  id: string;
  name: string;
  installed: boolean;
  running: boolean;
  port: number;
  defaultPort?: number;
  workspacePath?: string;
  lanAddress?: string | null;
  lanEnabled?: boolean;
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
  wakeMethods?: string[];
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

export interface EventAnchorItem {
  id: string;
  title: string;
  scope: 'shared' | 'personal';
  ownerAgentId: string;
  workspaceKey: string;
  parentEventId?: string | null;
  cues: string[];
  heatPct: number;
  lastActiveAt: number;
  firstTs: number;
  lastTs: number;
  status: 'active' | 'dormant';
  createdAt: number;
  updatedAt: number;
}

export interface EpisodicItem {
  id: number;
  ownerAgentId: string;
  visibility: 'shared_read' | 'private_only';
  workspaceKey: string;
  eventId?: string | null;
  title: string;
  body: string;
  cues: string[];
  sourceTxRefs: number[];
  emotionSource: 'none' | 'recorded' | 'inferred';
  emotionSnapshot?: Record<string, unknown> | null;
  status: string;
  createdAt: number;
  updatedAt: number;
}

export interface UnifiedRecallConfig {
  enabled: boolean;
  maxPasteChars: number;
  sessionStateTtlSec: number;
  ultraRareDfRatio: number;
  ultraRareMinDf: number;
  workQuota: number;
  episodicQuota: number;
  tauEpisodic: number;
  tauStatic: number;
  tauPool: number;
  cooldownTurns: number;
  cooldownPenalty: number;
}

export interface UnifiedRecallStatus {
  activeSessions: number;
  config: UnifiedRecallConfig;
}

export interface LogEntry {
  seq: number;
  ts: string;
  service: ServiceId;
  level: 'INFO' | 'WARN' | 'ERROR';
  message: string;
  meta?: Record<string, unknown>;
}

export interface DotWakeTarget {
  id: string;
  to: string;
  subjectPrefix?: string;
  from?: string;
}

export interface DotWakeSettings {
  enabled: boolean;
  from: string;
  to: string;
  clientId: string;
  clientSecret: string;
  refreshToken: string;
  clientSecretConfigured?: boolean;
  refreshTokenConfigured?: boolean;
  targets: DotWakeTarget[];
  proxy?: string;
}

// ── Git 板块（2026-12-09 重做：多仓库无限画布）──────────────────────────────

export interface GitRepo {
  path: string;
  name: string;
  isRepo: boolean;
  /** origin 的原始 URL（没有就是 null） */
  origin: string | null;
  /** 归一化后的 URL —— 判断「本地库」和「远端库」是不是同一个用这个 */
  originNormalized: string | null;
}

/**
 * 提交在哪边：两边都有 / 仅本地 / 仅远端。
 * ⚠️ 后端没查过远端时统一给 "local"，前端**不能**据此标「仅本地」——
 * 「还没查远端」和「查过、确实只在本地」是两回事。
 */
export type GitCommitState = 'both' | 'local' | 'remote';

export interface GitCommit {
  tags?: string[];
  sha: string;
  short: string;
  parents: string[];
  author: string;
  authorEmail: string;
  date: string;
  subject: string;
  /** 后端增强字段；老后端没有 → 前端按「没查过远端」处理 */
  state?: GitCommitState;
}

export interface GitBranch {
  ref: string;
  name: string;
  head: string;
  remote: boolean;
  /** 两边各有对方没有的新提交才算分叉；只是多走几步是 ahead / behind */
  diverged?: boolean;
  ahead?: number;
  behind?: number;
}

export interface GitGraph {
  canCreateTag?: boolean;
  repo: string;
  commits: GitCommit[];
  branches: GitBranch[];
  origin: string | null;
  originNormalized: string | null;
  /** 后端是否见过远端引用 —— false 时前端不标「仅本地」 */
  hasRemoteRefs?: boolean;
}

export interface GitStatusEntry {
  path: string;
  oldPath: string | null;
  status?: string;
  mode?: string;
  blob?: string;
}

export interface GitStashEntry {
  ref: string;
  branch: string;
  message: string;
}

export interface GitStatus {
  branch: string;
  head?: string;
  upstream: string | null;
  ahead: number;
  behind: number;
  staged: GitStatusEntry[];
  unstaged: GitStatusEntry[];
  untracked: GitStatusEntry[];
  dirty: boolean;
  inProgress?: string;
  stashes?: GitStashEntry[];
  stashCount?: number;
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
  /** 是不是合并提交（2026-12-09 补：合并提交默认对第一父提交算 diff） */
  merge?: boolean;
  /** 父提交个数；>1 才是合并提交 */
  parentCount?: number;
  /** 这次 diff 是相对第几个父提交算的（1 = 目标分支那边，2 = 带进来的那边） */
  parent?: number | null;
}

export interface GitScanResult {
  repos: Array<{ path: string; name: string }>;
  count: number;
  /** ⚠️ 扫到上限时为 true —— 不是「扫完了」 */
  truncated: boolean;
  root: string;
}

// ── 归因（谁提交的、谁推送的）──────────────────────────────────────────────
//
// ⚠️ 字段形状必须跟后端 `attribution.rs` 的记录一致（2026-12-10 复审抓到的错位）：
//    后端记录用的是 `ts` / `repo` / `branch` / `message` / `remote`，不是 `at` / `sha`；
//    `bySha` 里的 `committedBy` 是**名字字符串**（兼容字段），结构化署名在 `committed` / `pushed`。
//    原来这里把 `committedBy` 写成对象，前端读 `.agentName` 永远是 undefined —— 署名一直不显示。

/** 归因记录种类（`op` = 分支/合并这类操作） */
export type GitAttributionKind = 'commit' | 'push' | 'op' | 'merge' | 'branch';

/** 原始记录（一行一条，后端 append-only） */
export interface GitAttributionRecord {
  /** 操作时间：本地时区 RFC3339（UC 操作时间，不是 Git 提交时间） */
  ts: string;
  kind: GitAttributionKind;
  repo: string;
  /** 成员 ID —— 显示名要用办公室成员卡查当前称呼，不写死 */
  agentId?: string | null;
  /** 操作当时的名字快照 —— 成员卡后来删了也不能让旧记录变空 */
  agentName?: string | null;
  /** `uc` / `uc-id-only` / `unknown` */
  source?: string;
  branch?: string;
  /** commit 记录带一笔；push 记录带这一推覆盖的多笔 */
  shas?: string[];
  message?: string;
  remote?: string;
}

/** 结构化署名：带 id 与时间，前端拿 id 去查成员卡当前称呼 */
export interface GitAttributionActor {
  agentId: string | null;
  /** 名字快照（成员卡查不到时退回它） */
  agentName: string;
  /** 操作时间（同上，本地时区 RFC3339） */
  at: string;
  source?: string;
}

/** 按 sha 归并好的署名，节点悬浮直接用 */
export interface GitAttributionBySha {
  /** 名字快照（字符串，兼容字段） */
  committedBy?: string;
  pushedBy?: string;
  /** 结构化署名；没记录时是 null */
  committed?: GitAttributionActor | null;
  pushed?: GitAttributionActor | null;
  /** false = 外面直接跑的 git，没经过 UC —— 显示「操作者未知」，不靠 GitHub 署名猜 */
  known: boolean;
}

export interface GitAttribution {
  records: GitAttributionRecord[];
  bySha: Record<string, GitAttributionBySha>;
  skippedLines?: number;
  unknownOperator?: string;
}

// ── 写操作返回 ─────────────────────────────────────────────────────────────

export interface GitCommitResult {
  sha: string;
  short: string;
  branch: string;
  paths: string[];
}

export interface GitDiscardResult {
  discarded: string[];
  remainingDirty: boolean;
}

export interface GitStashPushResult {
  stashed: boolean;
  branch: string;
  stashCount: number;
  stashes: GitStashEntry[];
}

export interface GitStashPopResult {
  restored: boolean;
  branch: string;
  stashCount: number;
  stashes: GitStashEntry[];
}

export interface GitRollbackResult {
  mode: 'revert' | 'reset';
  branch: string;
  before: string;
  after: string;
  short: string;
  target: string;
}

export interface GitBranchCreateResult {
  branch: string;
  fromSha: string;
  checkedOut: boolean;
}

export interface GitBranchCheckoutResult {
  branch: string;
  previous: string;
  head: string;
}

export interface GitMergePreview {
  commits: GitCommit[];
  files: string[];
  alreadyUpToDate: boolean;
  fastForward: boolean;
  sourceSha: string;
  targetSha: string;
}

export interface GitMergeResult {
  before: string;
  after: string;
  fastForward: boolean;
  alreadyUpToDate: boolean;
  /**
   * 合到「历史提交 / 分支末端」两种入口的结局（#4767③）：
   * `noop` = 已经包含、什么都没做；`branch` = 目标是分支末端，走的是普通合并。
   * 都没有 `newBranch`，别当成「新建了临时分支」。
   */
  mode?: 'noop' | 'branch';
  /** 源已经包含在目标里（不建分支、不产生提交） */
  alreadyMerged?: boolean;
  /** 这一笔的改动已经在目标里（cherry-pick 的空操作） */
  alreadyApplied?: boolean;
  /** mode=branch 时合并进了哪条分支 */
  targetBranch?: string;
  /** 中间点合并新建的临时分支名（只有真建了才有） */
  newBranch?: string;
  createdBranch?: boolean;
}

/** 冲突时后端返回的形状（ok:false + code:'merge-conflict'） */
export interface GitMergeConflict {
  conflicted: string[];
}

export interface GitMergeResolveResult {
  file: string;
  choice: 'ours' | 'theirs' | 'manual';
  resolved: boolean;
  /** 还没解决的文件 */
  remaining: string[];
}

export interface GitFetchResult {
  remote: string;
  before: string;
  after: string;
  updated: boolean;
}

export interface GitPullResult {
  fastForward: boolean;
  before?: string;
  after?: string;
}

/** pull 分叉时后端返回的形状（ok:false + code:'diverged'） */
/**
 * 合并态（GET /api/merge/state）。
 *
 * 关掉冲突弹窗**不等于放弃合并** —— 仓库还停在 MERGING，重进页面要能恢复：
 * 还剩哪些文件、源和目标分别是哪条分支。
 */
export interface GitMergeState {
  merging: boolean;
  /** 还没解的文件 */
  conflicted: string[];
  /** 接收方（当前分支） */
  target: string;
  /** 带进来的那条分支（反查不到时是短 SHA） */
  source: string;
}

export interface GitPullDiverged {
  ahead: number;
  behind: number;
  localOnly: string[];
  remoteOnly: string[];
}

export interface GitPushResult {
  remote: string;
  branch: string;
  /** 远端那边这条分支叫什么（本地 `fix` 可能跟踪 `origin/hotfix`） */
  targetBranch?: string;
  head: string;
  shas: string[];
  /** 这次一共要推多少笔（`shas` 可能被截断） */
  total?: number;
  /** `shas` 被截断过（超过 500 笔只列了一部分） */
  truncated?: boolean;
  /** 工作区还有未提交改动（推的是已提交内容，未提交的不带走）——如实告知，不阻塞 */
  uncommitted?: boolean;
}

/**
 * **某条分支自己**的同步状态（`GET /api/branch/status`，只读）。
 *
 * ⚠️ 不能拿页面当前分支的 `git status` 冒充它（#4767①）：那样非当前分支的
 * ahead/behind/上游全是别人的，会误禁用推送、按错误基线算笔数。
 */
export interface GitBranchStatus {
  branch: string;
  head: string;
  commitCount: number;
  /** `origin/main` 这种；没配上游就是 null */
  upstream: string | null;
  upstreamRemote: string | null;
  upstreamBranch: string | null;
  ahead: number;
  behind: number;
  /** 是不是当前分支（拉取只作用于当前分支） */
  current: boolean;
  /** 这次算不算首次推送（与推送计划同源，#4777①） */
  firstPush: boolean;
}

/**
 * 二次确认要绑定预览到的目标（#4767①）：预览之后有人提交或改了配置，
 * 后端会报 stale-preview，让用户重新预览。
 */
export interface GitPushExpectation {
  head?: string;
  /** 要推的分支（与服务端计划里的 branch 对齐，#4777①） */
  branch?: string;
  remote?: string;
  targetBranch?: string;
}

export interface GitDiff {
  path: string;
  untracked: boolean;
  patch: string;
  truncated: boolean;
  totalBytes: number;
}

/**
 * 工作区文件全文（`GET /api/file`，只读）。
 *
 * 冲突「自己改」要先拿完整底稿，再按冲突标记范围替换 —— 只凭 diff 重建会丢未冲突行。
 * ⚠️ `truncated` 为 true 时内容不完整，**不能拿去写回**。
 */
export interface GitFile {
  path: string;
  binary: boolean;
  content: string;
  truncated: boolean;
  totalBytes: number;
}

// ── GitHub 侧（2026-12-10，全部经后端 → gh CLI）─────────────────────────────
//
// ⚠️ GitHub 的失败码（gh-not-installed / gh-not-logged-in / gh-offline / gh-forbidden /
//    gh-rate-limited / gh-failed / need-confirm）**不在这里定义** —— 它们并进了
//    `client.ts` 的 `GitErrorCode`（全板块只有一个错误码正本）。

export interface GitHubStatus {
  ghInstalled: boolean;
  ghVersion: string;
  /** 网络通不通（TCP 探针）—— 与「登没登录」是两回事 */
  online: boolean;
  loggedIn: boolean;
  login: string;
  scopes: string;
  gitProtocol: string;
  reason?: string;
}

export interface GitHubLoginSession {
  state: 'none' | 'pending' | 'done' | 'failed' | 'cancelled';
  id?: number;
  /** 一次性设备码，用户要在浏览器里输 */
  code?: string;
  url?: string;
  message?: string;
  login?: string;
}

export interface GitHubRepo {
  releaseSupported?: boolean;
  nameWithOwner: string;
  name: string;
  owner: { login: string };
  isPrivate: boolean;
  isFork: boolean;
  parent?: { nameWithOwner?: string } | null;
  stargazerCount: number;
  forkCount: number;
  description: string | null;
  url: string;
  defaultBranchRef?: { name: string } | null;
  pushedAt?: string;
  updatedAt?: string;
  isArchived: boolean;
  /** READ / WRITE / ADMIN / 什么都没有 → 按权限展示 */
  viewerPermission?: string;
  viewerHasStarred?: boolean;
  hasIssuesEnabled?: boolean;
  primaryLanguage?: { name: string } | null;
  licenseInfo?: { key?: string; name?: string } | null;
  visibility?: string;
}

export interface GitHubSearchRepo {
  fullName: string;
  description: string | null;
  stargazersCount: number;
  forksCount: number;
  language: string | null;
  updatedAt: string;
  isPrivate: boolean;
  isFork: boolean;
  owner: { login: string };
  url: string;
  license?: { key?: string; name?: string } | null;
  openIssuesCount: number;
  visibility: string;
  pushedAt: string;
  defaultBranch: string;
}

export interface GitHubPr {
  number: number;
  title: string;
  author: { login: string; is_bot?: boolean };
  headRefName: string;
  /** 源仓库（Fork 的 PR 指向别人的仓库） */
  headRepository?: { nameWithOwner: string } | null;
  headRepositoryOwner?: { login: string } | null;
  baseRefName: string;
  /** true = 来自 Fork；false = 同仓分支 */
  isCrossRepository: boolean;
  state: string;
  isDraft: boolean;
  createdAt: string;
  updatedAt: string;
  url: string;
  mergeable?: string;
  reviewDecision?: string;
  body?: string;
  additions?: number;
  deletions?: number;
  changedFiles?: number;
  labels?: { name: string }[];
  headRefOid?: string;
  baseRefOid?: string;
  maintainerCanModify?: boolean;
  closed?: boolean;
  closedAt?: string | null;
  mergedAt?: string | null;
}

export interface GitHubIssue {
  number: number;
  title: string;
  author: { login: string };
  state: string;
  createdAt: string;
  updatedAt: string;
  url: string;
  labels: { name: string; color?: string }[];
  body?: string;
  assignees?: { login: string }[];
  stateReason?: string | null;
}

/** 本地仓库 ↔ 远端仓库的关联（按 remote URL 归一化，不按路径）。 */
export interface GitHubRemoteLink {
  repo: string;
  remotes: {
    name: string;
    url: string;
    host: string | null;
    owner: string | null;
    repo: string | null;
    isGitHub: boolean;
  }[];
}

/** 远端提交图（不克隆）：形状与 GitGraph 对齐，前端复用同一套布局。 */
export interface GitHubRemoteGraph {
  owner: string;
  name: string;
  commits: GitCommit[];
  branches: { name: string; head: string }[];
  /** limit 是全局上限（不是每分支）——为 true 时前端要标「合并状态未判定」 */
  truncated: boolean;
  limit: number;
}

export interface GitHubCommitFile {
  filename: string;
  previousFilename?: string | null;
  status: string;
  additions: number;
  deletions: number;
  changes: number;
  patch: string;
}

export interface GitHubCommitDetail {
  sha: string;
  short: string;
  author: string;
  authorEmail: string;
  date: string;
  subject: string;
  body: string;
  parents: string[];
  htmlUrl: string;
  stats: {
    additions: number;
    deletions: number;
    total: number;
  };
  files: GitHubCommitFile[];
}

/**
 * 设置页可改的端口。
 *
 * ⚠️ 2026-12-09：故意**不含 git**。Git 板块第一版默认不启（`CONSOLE_ENABLE_GIT=1` 才启），
 * 端口由环境变量 `GIT_PORT` 定，不该出现在设置页让用户手改 ——
 * 所以这里不用 `Record<ServiceId, number>`（那会把 git 一起拉进来）。
 */
export type ConfigurablePort = 'control' | 'office' | 'memory' | 'media';

export interface AppSettings {
  address: string;
  theme: 'dark' | 'light' | 'system';
  minimizeToTray: boolean;
  debugMode: boolean;
  ports: Record<ConfigurablePort, number>;
  mcpAliveMin: number;
  dataRoot: string;
  dotWake: DotWakeSettings;
}

// ── 内嵌极简浏览器（Phase 1）──────────────────────────────────────────────

export interface BrowserRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export type BrowserUrlKind = 'none' | 'http' | 'about' | 'non_http' | 'unknown';

export interface BrowserStateDto {
  active?: boolean;
  url: string | null;
  urlKind?: BrowserUrlKind;
  title: string | null;
  visible: boolean;
  proxy: string | null;
  dataDir?: string | null;
  canGoBack?: boolean;
  canGoForward?: boolean;
  isLoading?: boolean;
  instanceId?: number;
  seq?: number;
}

export interface BrowserHistoryEntry {
  url: string;
  title: string;
  visitedAt: number | string;
}

export interface BrowserDownloadEntry {
  id: string;
  fileName: string;
  path: string;
  url: string;
  status: 'downloading' | 'finished' | 'failed';
  startedAt: number;
  finishedAt?: number | null;
}

// ── 数据库管理与库内历史快照 ──────────────────────────────────────────────────

export interface DbTableMetric {
  name: string;
  rows: number;
}

export interface ManagedDbMetric {
  id: string;
  label: string;
  group: 'core' | 'memo' | 'emotion' | string;
  relPath: string;
  exists: boolean;
  sizeBytes?: number;
  walBytes?: number;
  shmBytes?: number;
  totalDiskBytes?: number;
  pageSize?: number;
  pageCount?: number;
  freelistCount?: number;
  reclaimableBytes?: number;
  journalMode?: string;
  tableCount?: number;
  totalRows?: number;
  tables?: DbTableMetric[];
  error?: string;
}

export interface LegacyResidualItem {
  kind: string;
  relPath: string;
  isDir: boolean;
  bytes: number;
  fileCount: number;
}

export interface DbOverviewResponse {
  ok: boolean;
  generatedAt: number;
  dataRoot: string;
  summary: {
    dbCount: number;
    totalDbBytes: number;
    totalWalBytes: number;
    totalReclaimableBytes: number;
    logsBytes: number;
    logsFiles: number;
    snapshotsCount: number;
    snapshotsBytes: number;
    residualsCount: number;
    residualsBytes: number;
    exportsFiles: number;
    exportsBytes: number;
    legacyEmoRowsInMem: number;
    itemHistoryRows: number;
  };
  databases: ManagedDbMetric[];
  storage: {
    logs: {
      relPath: string;
      fileCount: number;
      bytes: number;
      oldestDate: string | null;
      newestDate: string | null;
    };
    snapshots: {
      relPath: string;
      count: number;
      bytes: number;
    };
    exports: {
      relPath: string;
      fileCount: number;
      bytes: number;
    };
    legacyResiduals: LegacyResidualItem[];
  };
}

export type DbMaintenanceAction = 'integrity' | 'checkpoint' | 'vacuum' | 'analyze';

export interface DbMaintenanceResultItem {
  id: string;
  label: string;
  ok: boolean;
  elapsedMs: number;
  beforeBytes?: number;
  afterBytes?: number;
  freedBytes?: number;
  detail?: Record<string, unknown>;
  error?: string;
}

export interface DbMaintenanceResponse {
  ok: boolean;
  action: DbMaintenanceAction;
  elapsedMs: number;
  results: DbMaintenanceResultItem[];
  error?: string;
}

export interface DbSnapshotFileEntry {
  dbId: string;
  label: string;
  group: string;
  fileName: string;
  relTarget: string;
  bytes: number;
  sha256: string;
}

export interface DbSnapshotManifest {
  id: string;
  createdAt: number;
  reason: string;
  label: string;
  scope: string;
  totalBytes: number;
  files: DbSnapshotFileEntry[];
}

export interface DbSnapshotsResponse {
  ok: boolean;
  count: number;
  totalBytes: number;
  snapshots: DbSnapshotManifest[];
}

export interface DbCleanupPayload {
  dryRun: boolean;
  snapshotBefore?: boolean;
  vacuumAfter?: boolean;
  toolCalls?: {
    keepDays?: number;
    keepMaxRows?: number;
  };
  eventsKeepDays?: number;
  auditKeepDays?: number;
  purgeLegacyEmoInMem?: boolean;
  logsKeepDays?: number;
  purgeLegacyResiduals?: boolean;
}

export interface DbCleanupPlanItem {
  key: string;
  label: string;
  rows?: number;
  files?: number;
  bytes: number;
}

export interface DbCleanupResponse {
  ok: boolean;
  dryRun: boolean;
  estimatedRows?: number;
  estimatedFileBytes?: number;
  preSnapshotId?: string | null;
  deletedRows?: number;
  deletedFiles?: number;
  freedFileBytes?: number;
  dbFreedBytes?: number;
  items: DbCleanupPlanItem[];
  error?: string;
}

export interface ItemHistoryRelatedRef {
  id: number;
  version?: number;
  title?: string;
}

export interface ItemHistoryEntry {
  historyId: number;
  itemId: number;
  version: number;
  action: string;
  actor: string;
  reason: string;
  title: string;
  summary: string;
  body: string;
  category: string;
  status: string;
  aliases?: string;
  keywords?: string;
  tier: string;
  relatedIds: ItemHistoryRelatedRef[];
  bodySha256: string;
  archivedAt: number;
  currentVersion?: number | null;
  currentTitle?: string | null;
  currentStatus?: string | null;
}

export interface ItemHistoryListResponse {
  ok: boolean;
  itemId: number;
  current: {
    id: number;
    version: number;
    title: string;
    summary: string;
    body: string;
    category: string;
    status: string;
    tier: string;
  } | null;
  count: number;
  versions: ItemHistoryEntry[];
}

export interface RecentHistoryResponse {
  ok: boolean;
  count: number;
  items: ItemHistoryEntry[];
}

// ── Git Worktree（Office v2，对齐 console-git/src/http_api.rs & ops.rs）────────

export interface GitWorktree {
  path: string;
  sha?: string;
  /** 已去掉 `refs/heads/` 前缀；detached HEAD 时为空 */
  branch?: string;
  main: boolean;
  current: boolean;
  /** 后端 `worktree_list` 已归一化为布尔值 */
  locked: boolean;
  /** 后端 `worktree_list` 已归一化为布尔值 */
  prunable: boolean;
  detached: boolean;
  bare: boolean;
}

export interface GitWorktreeListResult {
  repo: string;
  worktrees: GitWorktree[];
  count: number;
}

export interface GitWorktreeAddResult {
  path: string;
  branch: string;
  fromSha: string;
  attribution: GitAttributionRecord;
  /** Git 操作成功但归因写入失败时为错误文本，UI 应展示警告 */
  attributionError: string | null;
}

export interface GitWorktreeRemoveResult {
  removed: boolean;
  path: string;
  branch: string;
  forced: boolean;
  attribution: GitAttributionRecord;
  /** Git 操作成功但归因写入失败时为错误文本，UI 应展示警告 */
  attributionError: string | null;
}

// ── Office v2（对齐 console-office/src/v2_http.rs, v2_store.rs, v2_router.rs）─

export type OfficeV2MemberKind = 'local' | 'remote';
export type OfficeV2WakeMode = 'auto' | 'queue' | 'steer' | 'mute';
export type OfficeV2ReplyPolicy = 'silent' | 'none' | 'on_done' | 'needed';
export type OfficeV2DeliveryStatus =
  | 'ledgered'
  | 'accepted'
  | 'delivered'
  | 'queued'
  | 'offline'
  | 'skipped'
  | 'unknown'
  | 'failed';

export type OfficeV2ErrorCode =
  | 'OFFICE_UNAUTHORIZED'
  | 'OFFICE_SESSION_ID_REQUIRED'
  | 'OFFICE_WORKSPACE_REQUIRED'
  | 'OFFICE_ROOM_NOT_FOUND'
  | 'OFFICE_WORKSPACE_NOT_FOUND'
  | 'OFFICE_MESSAGE_NOT_FOUND'
  | 'OFFICE_REPLY_TARGET_NOT_FOUND'
  | 'OFFICE_REPLY_ROOM_MISMATCH'
  | 'OFFICE_LEGACY_PARAM_REJECTED'
  | 'OFFICE_ARCHIVE_READ_ONLY'
  | 'OFFICE_OP_DEPRECATED'
  | 'OFFICE_INVALID_ID_FORMAT'
  | 'OFFICE_INVALID_HANDOVER_ACTION'
  | 'OFFICE_IDENTITY_OVERRIDE_FORBIDDEN'
  | 'OFFICE_SUBTOOL_NOT_ALLOWED'
  | 'OFFICE_LOBBY_PROTECTED'
  | 'OFFICE_STORE_OP_UNAVAILABLE';

export interface OfficeV2ApiError {
  ok?: false;
  code: OfficeV2ErrorCode | string;
  httpStatus?: number;
  field?: string;
  message: string;
  retryable?: boolean;
  op?: string;
  details?: Record<string, unknown>;
}

export interface OfficeV2Workspace {
  id: string;
  name: string;
  path: string;
  room_id: string;
  created_at: string;
  updated_at: string;
}

export interface OfficeV2Room {
  id: string;
  workspace_id: string;
  name: string;
  topic: string;
  archived: boolean;
  created_at: string;
  updated_at: string;
}

export interface OfficeV2RoomMember {
  room_id: string;
  agent_id: string;
  kind: OfficeV2MemberKind;
  active_session_id: string;
  handover_in_progress: boolean;
  handover_token: string;
  handover_started_at: string;
  wake_mode: OfficeV2WakeMode;
  last_read_cursor: number;
  last_read_msg_id: string;
  joined_at: string;
}

export interface OfficeV2Message {
  cursor: number;
  id: string;
  request_id: string;
  room_id: string;
  from_agent: string;
  from_session: string;
  mentions: string[];
  reply_to: string;
  reply_policy: OfficeV2ReplyPolicy;
  body: string;
  attachments: unknown[];
  created_at: string;
}

export interface OfficeV2Delivery {
  msg_id: string;
  agent_id: string;
  delivery_id: string;
  target_session_snapshot: string;
  driver: string;
  status: OfficeV2DeliveryStatus;
  detail: string;
  updated_at: string;
}

export interface OfficeV2PlannedWake {
  targetAgentId: string;
  targetSessionId: string | null;
  wakeMode: OfficeV2WakeMode;
  deliveryId: string;
  eventId: string;
  wakeText: string;
}

export interface OfficeV2WorkspacesResponse {
  ok: boolean;
  workspaces: OfficeV2Workspace[];
}

export interface OfficeV2RegisterWorkspaceRequest {
  name?: string;
  path: string;
}

export interface OfficeV2RegisterWorkspaceResponse {
  ok: boolean;
  workspace: OfficeV2Workspace;
  room: OfficeV2Room;
}

export interface OfficeV2RoomsResponse {
  ok: boolean;
  rooms: OfficeV2Room[];
}

export interface OfficeV2RoomMembersResponse {
  ok: boolean;
  roomId: string;
  members: OfficeV2RoomMember[];
}

export interface OfficeV2UpsertMemberRequest {
  agent_id: string;
  kind: OfficeV2MemberKind;
  wake_mode?: OfficeV2WakeMode;
}

export interface OfficeV2MemberResponse {
  ok: boolean;
  member: OfficeV2RoomMember;
}

export type OfficeV2HandoverAction = 'begin' | 'finish' | 'cancel' | 'recover';

export interface OfficeV2HandoverRequest {
  action: OfficeV2HandoverAction;
  agent_id: string;
  expected_old_session?: string;
  token?: string;
  new_session_id?: string;
  max_age_secs?: number;
}

export interface OfficeV2HandoverResponse {
  ok: boolean;
  action: OfficeV2HandoverAction;
  /** 仅 `action === 'begin'` 返回 */
  token?: string;
  /** 仅 `action === 'recover'` 返回 */
  recovered?: boolean;
  /** `action === 'recover'` 且 `recovered === false` 时缺省 */
  member?: OfficeV2RoomMember;
}

export interface OfficeV2MessagesPageQuery {
  after_cursor?: number;
  before_cursor?: number;
  limit?: number;
}

export interface OfficeV2MessagesPageResponse {
  ok: boolean;
  roomId: string;
  items: OfficeV2Message[];
  hasMore: boolean;
  nextCursor: number | null;
  prevCursor: number | null;
}

export interface OfficeV2SendMessageRequest {
  from_agent: string;
  body: string;
  session_id?: string;
  workspace_id?: string;
  reply_to?: string;
  reply_policy: OfficeV2ReplyPolicy;
  mentions: string[];
  attachments?: unknown[];
  request_id?: string;
  kind?: OfficeV2MemberKind;
}

export interface OfficeV2SendMessageResponse {
  ok: boolean;
  duplicate: boolean;
  roomId: string;
  roomName: string;
  resolvedFromSession: string;
  resolvedReplyTargetAgent: string | null;
  resolvedReplyTargetSession: string | null;
  replyPolicy: OfficeV2ReplyPolicy;
  message: OfficeV2Message;
  deliveries: OfficeV2Delivery[];
  plannedWakes: OfficeV2PlannedWake[];
  unreadIncrementedFor: string[];
}

export interface OfficeV2MarkReadRequest {
  agent_id: string;
  up_to_cursor: number;
  msg_id: string;
}

export interface OfficeV2MarkReadResponse {
  ok: boolean;
  member: OfficeV2RoomMember;
  unreadCount: number;
}

export interface OfficeV2MessageResponse {
  ok: boolean;
  message: OfficeV2Message;
}

export interface OfficeV2DeliveriesResponse {
  ok: boolean;
  msgId: string;
  deliveries: OfficeV2Delivery[];
}

export interface OfficeV2ArchiveMessagesQuery {
  seq?: number;
  msg_id?: string;
  after_seq?: number;
  limit?: number;
}

export interface OfficeV2ArchiveMessagesResponse {
  ok: boolean;
  readOnly: true;
  archiveConfigured: boolean;
  items: Record<string, unknown>[];
}

export interface OfficeV2EventsTicketResponse {
  ok: boolean;
  ticket?: string;
  expiresInSecs?: number;
  code?: string;
  message?: string;
}

export type OfficeV2Event =
  | {
      type: 'message_created';
      room_id: string;
      msg_id: string;
      cursor: number;
      from_agent: string;
      created_at: string;
    }
  | {
      type: 'delivery_updated';
      room_id: string;
      msg_id: string;
      agent_id: string;
      delivery_id: string;
      status: OfficeV2DeliveryStatus;
      detail: string;
      updated_at: string;
    }
  | {
      type: 'member_slot_updated';
      room_id: string;
      agent_id: string;
      kind: OfficeV2MemberKind;
      active_session_id: string;
      handover_in_progress: boolean;
      wake_mode: OfficeV2WakeMode;
      last_read_cursor: number;
    }
  | {
      type: 'room_updated';
      room_id: string;
      workspace_id: string;
      name: string;
      archived: boolean;
    }
  | {
      type: 'lagged';
      skipped: number;
      timestamp: string;
    };

export interface ItemHistoryRestoreResponse {
  ok: boolean;
  itemId?: number;
  restoredFromHistoryId?: number;
  restoredFromVersion?: number;
  newVersion?: number;
  revivedSources?: number[];
  error?: string;
  code?: string;
}
