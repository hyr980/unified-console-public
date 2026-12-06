namespace UnifiedConsole.Desktop.Models;

public sealed class MemoryRecallResponse
{
    [JsonPropertyName("items")]
    public List<MemoryRecallItem> Items { get; set; } = new();

    [JsonPropertyName("block")]
    public string? Block { get; set; }

    [JsonPropertyName("mode")]
    public string? Mode { get; set; }

    [JsonPropertyName("tookMs")]
    public int TookMs { get; set; }
}

public sealed class MemoryRecallItem
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("categorySeq")]
    public int? CategorySeq { get; set; }

    [JsonPropertyName("rel")]
    public string? Rel { get; set; }

    [JsonPropertyName("head")]
    public string Head { get; set; } = string.Empty;

    [JsonPropertyName("score")]
    public double Score { get; set; }

    [JsonPropertyName("author")]
    public string? Author { get; set; }

    [JsonPropertyName("authorName")]
    public string? AuthorName { get; set; }

    [JsonPropertyName("stale")]
    public bool Stale { get; set; }

    [JsonPropertyName("staleAgeDays")]
    public int? StaleAgeDays { get; set; }

    [JsonIgnore]
    public string AuthorDisplay =>
        !string.IsNullOrWhiteSpace(AuthorName) ? AuthorName! :
        !string.IsNullOrWhiteSpace(Author) ? Author! : "未记录作者";
}

public sealed class MemoryDetail
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("rel")]
    public string? Rel { get; set; }

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("tag")]
    public string? Tag { get; set; }

    [JsonPropertyName("mtime")]
    public string? Mtime { get; set; }

    [JsonPropertyName("summary")]
    public string? Summary { get; set; }

    [JsonPropertyName("body")]
    public string Body { get; set; } = string.Empty;

    [JsonPropertyName("bodyWithAttachments")]
    public string? BodyWithAttachments { get; set; }

    [JsonPropertyName("status")]
    public string? Status { get; set; }

    [JsonPropertyName("version")]
    public int Version { get; set; }

    [JsonPropertyName("source")]
    public string? Source { get; set; }

    [JsonPropertyName("author_id")]
    public string? AuthorId { get; set; }

    [JsonPropertyName("author_name")]
    public string? AuthorName { get; set; }

    [JsonPropertyName("domain")]
    public string? Domain { get; set; }

    [JsonPropertyName("tier")]
    public string? Tier { get; set; }

    [JsonPropertyName("importance")]
    public int Importance { get; set; }

    [JsonPropertyName("db")]
    public string? Db { get; set; }

    [JsonPropertyName("attachments")]
    public List<JsonElement> Attachments { get; set; } = new();

    [JsonPropertyName("stale")]
    public MemoryStaleInfo? Stale { get; set; }

    [JsonPropertyName("timeline")]
    public MemoryTimeline? Timeline { get; set; }

    [JsonIgnore]
    public string AuthorDisplay =>
        !string.IsNullOrWhiteSpace(AuthorName) ? AuthorName! :
        !string.IsNullOrWhiteSpace(AuthorId) ? AuthorId! : "未记录作者";
}

public sealed class MemoryStaleInfo
{
    [JsonPropertyName("stale")]
    public bool Stale { get; set; }

    [JsonPropertyName("ageDays")]
    public int? AgeDays { get; set; }

    [JsonPropertyName("note")]
    public string? Note { get; set; }
}

public sealed class MemoryTimeline
{
    [JsonPropertyName("lastRead")]
    public string? LastRead { get; set; }

    [JsonPropertyName("readCount")]
    public int ReadCount { get; set; }

    [JsonPropertyName("importedAt")]
    public string? ImportedAt { get; set; }

    [JsonPropertyName("updatedAt")]
    public string? UpdatedAt { get; set; }

    [JsonPropertyName("verifiedAt")]
    public string? VerifiedAt { get; set; }

    [JsonPropertyName("version")]
    public int Version { get; set; }
}

public sealed class MemoryCategoriesResponse
{
    [JsonPropertyName("domain")]
    public string Domain { get; set; } = "memory";

    [JsonPropertyName("categories")]
    public List<MemoryCategorySummary> Categories { get; set; } = new();
}

public sealed class MemoryCategorySummary
{
    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("n")]
    public int Count { get; set; }

    [JsonPropertyName("seq")]
    public int? Seq { get; set; }
}

public sealed class MemoryCategoryItemsResponse
{
    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("domain")]
    public string Domain { get; set; } = "memory";

    [JsonPropertyName("items")]
    public List<MemoryCategoryItem> Items { get; set; } = new();
}

public sealed class MemoryCategoryItem
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("summary")]
    public string Summary { get; set; } = string.Empty;

    [JsonPropertyName("tag")]
    public string? Tag { get; set; }

    [JsonPropertyName("mtime")]
    public string? Mtime { get; set; }

    [JsonPropertyName("status")]
    public string? Status { get; set; }
}

public sealed class MemoryCatalogResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("memory")]
    public CatalogSectionCount? Memory { get; set; }

    [JsonPropertyName("handover")]
    public CatalogSectionCount? Handover { get; set; }

    [JsonPropertyName("written")]
    public bool Written { get; set; }

    [JsonPropertyName("preview")]
    public string Preview { get; set; } = string.Empty;
}

public sealed class CatalogSectionCount
{
    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("categories")]
    public int? Categories { get; set; }

    [JsonPropertyName("workspaces")]
    public int? Workspaces { get; set; }
}

// ── Real Agent Permanent Layer (/bucket/agent/*) DTOs ──

public sealed class AgentBucketListResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("bucket")]
    public string Bucket { get; set; } = "agent";

    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("items")]
    public List<AgentBucketMemo> Items { get; set; } = [];
}

public sealed class AgentBucketMemo
{
    [JsonPropertyName("id")]
    public long Id { get; set; }

    [JsonPropertyName("topic")]
    public string Topic { get; set; } = string.Empty;

    [JsonPropertyName("content")]
    public string Content { get; set; } = string.Empty;

    [JsonPropertyName("detail")]
    public string? Detail { get; set; }

    [JsonPropertyName("keywords")]
    public string? Keywords { get; set; }

    [JsonPropertyName("source_item_id")]
    public long? SourceItemId { get; set; }

    [JsonPropertyName("created_at")]
    public long CreatedAt { get; set; }

    [JsonPropertyName("updated_at")]
    public long? UpdatedAt { get; set; }

    [JsonPropertyName("status")]
    public string Status { get; set; } = "active";
}

public sealed class AgentBucketVersionsResponse
{
    public AgentBucketVersion? Current { get; init; }
    public List<AgentBucketVersion> History { get; init; } = [];
}

public sealed class AgentBucketVersion
{
    public int Version { get; init; }
    public string Content { get; init; } = string.Empty;
    public string? Detail { get; init; }
}

public sealed class AgentBucketStatsResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("bucket")]
    public string Bucket { get; set; } = "agent";

    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    [JsonPropertyName("total")]
    public int Total { get; set; }

    [JsonPropertyName("active")]
    public int Active { get; set; }

    [JsonPropertyName("superseded")]
    public int Superseded { get; set; }
}

public sealed class AgentBucketInjectResponse
{
    public int Cap { get; init; }

    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("bucket")]
    public string Bucket { get; set; } = "agent";

    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    [JsonPropertyName("text")]
    public string Text { get; set; } = string.Empty;

    [JsonPropertyName("chars")]
    public int Chars { get; set; }

    [JsonPropertyName("kept")]
    public int Kept { get; set; }

    [JsonPropertyName("dropped")]
    public int Dropped { get; set; }
}

// ── 情绪 v2 真实接口（`/emotion2/state`、`/emotion2/agents`）──
//
// ⚠️ 2026-11-19 加：原来情绪页整套是 Mock（`EmotionViewModel.LoadEmotion` 第一行就是
//    `_mock.GetEmotion(...)`），端点一个都没调。下面这些是按**后端真实返回**建的，
//    字段名跟 `backend/memory/service/lib/emotion2/engine.mjs` 的 `currentState()` 对齐（都是小驼峰）。
//
// ⚠️ 别凭印象加字段：这些形状是 2026-11-19 直接打 `/emotion2/state?agent=fish` 看回来的。

public sealed class EmotionStateResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    /// <summary>这个 agent 有没有情绪记录。true 时 mood/episodes 可能仍为空（还没攒够片段）。</summary>
    [JsonPropertyName("empty")]
    public bool Empty { get; set; }

    /// <summary>最近一次轮次结算的墙钟毫秒。空库时为 0。</summary>
    [JsonPropertyName("wallAt")]
    public long WallAt { get; set; }

    /// <summary>
    /// 距最近一轮结算过了多久（**分钟，带小数**，后端 `+toFixed(1)` 出来的）。
    /// ⚠️ 别写成 `int?` —— 实测回的是 `23.1` 这种，声明成整数会让整个反序列化抛
    /// `The JSON value could not be converted to System.Nullable&lt;int&gt;`，
    /// 而那会被上层当成"读不到情绪"，看着像没有数据。2026-11-19 真撞过一次。
    /// </summary>
    [JsonPropertyName("ageMinutes")]
    public double? AgeMinutes { get; set; }

    [JsonPropertyName("effort")]
    public double? Effort { get; set; }

    [JsonPropertyName("outcome")]
    public double? Outcome { get; set; }

    [JsonPropertyName("va")]
    public EmotionVa? Va { get; set; }

    [JsonPropertyName("dominance")]
    public double? Dominance { get; set; }

    [JsonPropertyName("episodes")]
    public EmotionEpisodeSet? Episodes { get; set; }

    [JsonPropertyName("userEpisodes")]
    public EmotionEpisodeSet? UserEpisodes { get; set; }

    [JsonPropertyName("intensity")]
    public double? Intensity { get; set; }

    [JsonPropertyName("labels")]
    public List<EmotionLabelDto> Labels { get; set; } = new();

    [JsonPropertyName("mood")]
    public EmotionMoodDto? Mood { get; set; }

    [JsonPropertyName("note")]
    public string? Note { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class EmotionVa
{
    [JsonPropertyName("valence")]
    public double Valence { get; set; }

    [JsonPropertyName("arousal")]
    public double Arousal { get; set; }
}

public sealed class EmotionMoodDto
{
    [JsonPropertyName("v")]
    public double V { get; set; }

    [JsonPropertyName("a")]
    public double A { get; set; }

    [JsonPropertyName("label")]
    public string Label { get; set; } = string.Empty;
}

public sealed class EmotionLabelDto
{
    [JsonPropertyName("en")]
    public string En { get; set; } = string.Empty;

    [JsonPropertyName("zh")]
    public string Zh { get; set; } = string.Empty;

    [JsonPropertyName("weight")]
    public double Weight { get; set; }
}

public sealed class EmotionEpisodeSet
{
    [JsonPropertyName("items")]
    public List<EmotionEpisodeDto> Items { get; set; } = new();

    [JsonPropertyName("empty")]
    public bool Empty { get; set; }
}

public sealed class EmotionEpisodeDto
{
    [JsonPropertyName("zh")]
    public string? Zh { get; set; }

    [JsonPropertyName("en")]
    public string? En { get; set; }

    [JsonPropertyName("intensity")]
    public double Intensity { get; set; }

    /// <summary>这条片段已经衰减了多久（小时）。显示层用它算「已多久」。</summary>
    [JsonPropertyName("ageH")]
    public double AgeH { get; set; }

    [JsonPropertyName("importance")]
    public double Importance { get; set; }

    [JsonPropertyName("causeZh")]
    public string? CauseZh { get; set; }

    [JsonPropertyName("sourceText")]
    public string? SourceText { get; set; }
}

public sealed class EmotionAgentsResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("default")]
    public string? Default { get; set; }

    [JsonPropertyName("agents")]
    public List<EmotionAgentDto> Agents { get; set; } = new();
}

public sealed class EmotionAgentDto
{
    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    /// <summary>⚠️ 已剔除「0 步却有工具调用」的历史脏行，不是原始行数（见 rounds.mjs 的 SANE_ROUND_SQL）。</summary>
    [JsonPropertyName("rounds")]
    public int Rounds { get; set; }

    [JsonPropertyName("episodes")]
    public int Episodes { get; set; }

    [JsonPropertyName("lastAt")]
    public long? LastAt { get; set; }
}

// ── Mock-only models for Batch 2 endpoints (Permanent Layer, Background Jobs, Emotion, Closing Reminder) ──

public sealed class PermanentLayerVersion
{
    public int Version { get; init; }
    public string SlotLabel { get; init; } = string.Empty;
    public string UpdatedAt { get; init; } = string.Empty;
    public string UpdatedBy { get; init; } = string.Empty;
    public int UsedChars { get; init; }
    public int BudgetChars { get; init; }
    public string Content { get; init; } = string.Empty;
}

public sealed class MaintenanceTasksResponse
{
    public List<MaintenanceTaskDto> Tasks { get; init; } = [];
}

public sealed class MaintenanceTaskDto
{
    public string Id { get; init; } = string.Empty;
    public string Kind { get; init; } = string.Empty;
    public string State { get; init; } = string.Empty;
    public string? LeaseOwner { get; init; }
    public long CreatedAt { get; init; }
    public int Total { get; init; }
    public string? Error { get; init; }
    public JsonElement Result { get; init; }
}

public sealed class BackgroundJobItem
{
    public string JobId { get; init; } = string.Empty;
    public string Kind { get; init; } = string.Empty; // digest | dream
    public string Status { get; init; } = string.Empty; // queued | running | completed | failed
    public string ClaimedBy { get; init; } = string.Empty;
    public string CreatedAt { get; init; } = string.Empty;
    public string Summary { get; init; } = string.Empty;
    public string OutputDetail { get; init; } = string.Empty;
    public string SourceIds { get; init; } = string.Empty;
}

public sealed class EmotionSnapshot
{
    public string AgentId { get; init; } = string.Empty;
    public string MoodLabel { get; init; } = string.Empty;
    public double Valence { get; init; }
    public double Arousal { get; init; }
    public string Note { get; init; } = string.Empty;
    public List<EmotionTimelineEntry> Timeline { get; init; } = new();
    public bool EnableInjection { get; set; } = true;
    public double Sensitivity { get; set; } = 0.6;
}

public sealed class EmotionTimelineEntry
{
    public string Time { get; init; } = string.Empty;
    public string Mood { get; init; } = string.Empty;
    public string Trigger { get; init; } = string.Empty;
}

public sealed class ClosingReminderConfig
{
    public string AgentId { get; set; } = string.Empty;
    public bool Enabled { get; set; } = true;
    public int ToolCallThreshold { get; set; } = 12;
    public int CooldownMinutes { get; set; } = 15;
    public bool IncludeHandoffPrompt { get; set; } = true;
    public string MaintenanceWorkspace { get; set; } = string.Empty;
}
