using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

/// <summary>
/// Holds explicit Mock fixtures for Batch 2 endpoints (Permanent Layer 3-version history,
/// Background Digest/Dreaming tasks, Per-Agent Emotion, and Closing Reminder settings),
/// as well as optional offline preview fixtures when local services are stopped.
/// </summary>
public sealed class MockDataService
{
    private readonly Dictionary<string, List<PermanentLayerVersion>> _permanentLayers = new(StringComparer.OrdinalIgnoreCase);
    private readonly Dictionary<string, EmotionSnapshot> _emotions = new(StringComparer.OrdinalIgnoreCase);
    private readonly Dictionary<string, ClosingReminderConfig> _closingConfigs = new(StringComparer.OrdinalIgnoreCase);
    private readonly List<BackgroundJobItem> _jobs = new();

    public MockDataService()
    {
        SeedBatch2Mocks();
    }

    private void SeedBatch2Mocks()
    {
        _permanentLayers["fish"] =
        [
            new PermanentLayerVersion
            {
                Version = 4,
                SlotLabel = "当前版 v4",
                UpdatedAt = "2026-11-17 19:40",
                UpdatedBy = "fish (maintenance)",
                UsedChars = 1420,
                BudgetChars = 2400,
                Content =
                    "# 维护 Agent · 永久层 (v4)\n\n" +
                    "## 身份与红线\n" +
                    "- 主责：统一控制台 4.0 后端与宿主接入。\n" +
                    "- 红线：不得越权删除用户项目文件；修改核心契约先过回归脚本。\n\n" +
                    "## 长期工程经验\n" +
                    "- 办公室账本 board.jsonl 为单写者无锁文件，严禁多进程同时写。\n" +
                    "- 出站唤醒地址按绑定 / 成员卡 / 控制面时间戳比较取最新，禁止写死优先级。\n" +
                    "- 记忆库 `/account/open` 需先过控制面身份归一化校验。"
            },
            new PermanentLayerVersion
            {
                Version = 3,
                SlotLabel = "前 1 版 v3",
                UpdatedAt = "2026-11-17 16:12",
                UpdatedBy = "fish (maintenance)",
                UsedChars = 1310,
                BudgetChars = 2400,
                Content =
                    "# 维护 Agent · 永久层 (v3)\n\n" +
                    "## 身份与红线\n" +
                    "- 主责：统一控制台 4.0 后端与宿主接入。\n" +
                    "- 红线：不得越权删除用户项目文件。\n\n" +
                    "## 长期工程经验\n" +
                    "- 办公室账本 board.jsonl 为单写者无锁文件。\n" +
                    "- 托管进程启动必须 detached + 文件日志重定向，不能接管道。"
            },
            new PermanentLayerVersion
            {
                Version = 2,
                SlotLabel = "前 2 版 v2",
                UpdatedAt = "2026-11-17 11:05",
                UpdatedBy = "migrator-3.0",
                UsedChars = 980,
                BudgetChars = 2400,
                Content =
                    "# 维护 Agent · 永久层 (v2)\n\n" +
                    "## 身份与红线\n" +
                    "- 从 3.0 迁移初始版本。\n" +
                    "- 负责办公室与记忆库本地服务开发。"
            }
        ];

        _permanentLayers["codex"] =
        [
            new PermanentLayerVersion
            {
                Version = 2,
                SlotLabel = "当前版 v2",
                UpdatedAt = "2026-11-17 18:10",
                UpdatedBy = "fish (maintenance)",
                UsedChars = 840,
                BudgetChars = 2400,
                Content =
                    "# Codex (GPT) · 永久层 (v2)\n\n" +
                    "## 职责\n" +
                    "- 负责 4.0 架构设计、验收标准与实测抽查。\n" +
                    "- 所有交付必须附可复现脚本、实际 HTTP 样本与边界确认。"
            },
            new PermanentLayerVersion
            {
                Version = 1,
                SlotLabel = "前 1 版 v1",
                UpdatedAt = "2026-11-17 12:30",
                UpdatedBy = "manual-init",
                UsedChars = 520,
                BudgetChars = 2400,
                Content =
                    "# Codex (GPT) · 永久层 (v1)\n\n" +
                    "- 架构与验收负责人。"
            }
        ];

        _permanentLayers["antigravity"] =
        [
            new PermanentLayerVersion
            {
                Version = 1,
                SlotLabel = "当前版 v1",
                UpdatedAt = "2026-11-17 21:20",
                UpdatedBy = "manual-init",
                UsedChars = 610,
                BudgetChars = 2400,
                Content =
                    "# Antigravity (Gemini) · 永久层 (v1)\n\n" +
                    "## 职责\n" +
                    "- 负责 4.0 WPF Fluent 桌面控制台前端设计、DC 风格群聊与记忆库可视化。\n" +
                    "- 风格要求：紧凑群聊摘要 + 长文折叠 + 个人文件收件箱。"
            }
        ];

        _emotions["fish"] = new EmotionSnapshot
        {
            AgentId = "fish",
            MoodLabel = "专注干活中（略被监工压迫）",
            Valence = 0.58,
            Arousal = 0.72,
            Note = "刚通过第五轮后端验收，正在等待联调反馈。",
            EnableInjection = true,
            Sensitivity = 0.65,
            Timeline =
            [
                new EmotionTimelineEntry { Time = "21:10", Mood = "如释重负 (+0.6)", Trigger = "第五轮验收两条修完通过" },
                new EmotionTimelineEntry { Time = "20:18", Mood = "紧绷 (-0.2)", Trigger = "GPT 补测打回 3 处边界问题" },
                new EmotionTimelineEntry { Time = "19:51", Mood = "豁然开朗 (+0.4)", Trigger = "老板点破身份与永久层整合" }
            ]
        };

        _emotions["codex"] = new EmotionSnapshot
        {
            AgentId = "codex",
            MoodLabel = "冷静审慎",
            Valence = 0.52,
            Arousal = 0.35,
            Note = "已输出 17 组实测 JSON 与 WPF 联调交接清单。",
            EnableInjection = true,
            Sensitivity = 0.40,
            Timeline =
            [
                new EmotionTimelineEntry { Time = "21:28", Mood = "客观平稳 (+0.5)", Trigger = "完成前端联调交接采集" },
                new EmotionTimelineEntry { Time = "18:50", Mood = "严格把关 (+0.1)", Trigger = "逐条核对 18 套测试与补测" }
            ]
        };

        _emotions["antigravity"] = new EmotionSnapshot
        {
            AgentId = "antigravity",
            MoodLabel = "干劲十足",
            Valence = 0.85,
            Arousal = 0.68,
            Note = "接到 4.0 WPF Fluent 前端正式开工通知。",
            EnableInjection = true,
            Sensitivity = 0.70,
            Timeline =
            [
                new EmotionTimelineEntry { Time = "21:30", Mood = "兴奋 (+0.85)", Trigger = "拿到真实 JSON 交接，开始搭建桌面端" },
                new EmotionTimelineEntry { Time = "19:06", Mood = "得意 (+0.75)", Trigger = "顺手搓出 Context Meter 侧栏插件" }
            ]
        };

        _jobs.AddRange(
        [
            new BackgroundJobItem
            {
                JobId = "job-digest-019",
                Kind = "digest",
                Status = "completed",
                ClaimedBy = "fish (maintenance)",
                CreatedAt = "2026-11-17 19:35",
                Summary = "整理 4.0 身份校验与出站寻址经验，更新 fish 永久层至 v4",
                SourceIds = "mem://1042, mem://1048",
                OutputDetail = "已提炼 2 条核心经验并写入 fish.db；未触发人设冲突，预算剩余 980 字。"
            },
            new BackgroundJobItem
            {
                JobId = "job-dream-007",
                Kind = "dream",
                Status = "queued",
                ClaimedBy = "待 维护 Agent 维护工作区领取",
                CreatedAt = "2026-11-17 20:50",
                Summary = "从静态冷条目抽样复核 3.0 历史迁移索引关联",
                SourceIds = "mem://0311, mem://0492, mem://0815",
                OutputDetail = "等待后台维护窗口；预览阶段未改动热度与关系表。"
            }
        ]);

        _closingConfigs["fish"] = new ClosingReminderConfig
        {
            AgentId = "fish",
            Enabled = true,
            ToolCallThreshold = 10,
            CooldownMinutes = 15,
            IncludeHandoffPrompt = true,
            MaintenanceWorkspace = @".maintenance\fish"
        };
        _closingConfigs["codex"] = new ClosingReminderConfig
        {
            AgentId = "codex",
            Enabled = true,
            ToolCallThreshold = 15,
            CooldownMinutes = 20,
            IncludeHandoffPrompt = true,
            MaintenanceWorkspace = @".maintenance\fish"
        };
        _closingConfigs["antigravity"] = new ClosingReminderConfig
        {
            AgentId = "antigravity",
            Enabled = true,
            ToolCallThreshold = 12,
            CooldownMinutes = 15,
            IncludeHandoffPrompt = true,
            MaintenanceWorkspace = @".maintenance\fish"
        };
    }

    public List<PermanentLayerVersion> GetPermanentVersions(string agentId)
    {
        if (string.IsNullOrWhiteSpace(agentId) || !_permanentLayers.TryGetValue(agentId, out var list))
        {
            // New Agent starts with empty permanent layer per §3 & §7!
            return [];
        }
        return [.. list];
    }

    public PermanentLayerVersion RestorePermanentVersion(string agentId, int targetVersion)
    {
        if (!_permanentLayers.TryGetValue(agentId, out var list) || list.Count == 0)
        {
            throw new InvalidOperationException($"Agent {agentId} 暂无可恢复的永久层版本");
        }

        var source = list.FirstOrDefault(v => v.Version == targetVersion)
            ?? throw new InvalidOperationException($"找不到版本 v{targetVersion}");

        var nextVer = list.Max(v => v.Version) + 1;
        var restored = new PermanentLayerVersion
        {
            Version = nextVer,
            SlotLabel = $"当前版 v{nextVer}（恢复自 v{targetVersion}）",
            UpdatedAt = DateTime.Now.ToString("yyyy-MM-dd HH:mm"),
            UpdatedBy = "boss (UI 恢复)",
            UsedChars = source.Content.Length,
            BudgetChars = source.BudgetChars,
            Content = source.Content
        };

        var updated = new List<PermanentLayerVersion> { restored };
        for (var i = 0; i < Math.Min(2, list.Count); i++)
        {
            var old = list[i];
            updated.Add(new PermanentLayerVersion
            {
                Version = old.Version,
                SlotLabel = $"前 {i + 1} 版 v{old.Version}",
                UpdatedAt = old.UpdatedAt,
                UpdatedBy = old.UpdatedBy,
                UsedChars = old.UsedChars,
                BudgetChars = old.BudgetChars,
                Content = old.Content
            });
        }

        _permanentLayers[agentId] = updated;
        return restored;
    }

    public List<BackgroundJobItem> GetBackgroundJobs() => [.. _jobs];

    public EmotionSnapshot? GetEmotion(string agentId)
    {
        if (string.IsNullOrWhiteSpace(agentId) || !_emotions.TryGetValue(agentId, out var snap))
        {
            return null;
        }
        return snap;
    }

    public ClosingReminderConfig GetClosingConfig(string agentId)
    {
        if (string.IsNullOrWhiteSpace(agentId))
        {
            return new ClosingReminderConfig { AgentId = "unknown" };
        }
        if (!_closingConfigs.TryGetValue(agentId, out var cfg))
        {
            cfg = new ClosingReminderConfig
            {
                AgentId = agentId,
                Enabled = true,
                ToolCallThreshold = 12,
                CooldownMinutes = 15,
                IncludeHandoffPrompt = true,
                MaintenanceWorkspace = @".maintenance\fish"
            };
            _closingConfigs[agentId] = cfg;
        }
        return cfg;
    }

    public void SaveClosingConfig(ClosingReminderConfig cfg)
    {
        _closingConfigs[cfg.AgentId] = cfg;
    }

    // ── Offline fallback samples for previewing UI before starting local Node backend ──

    public static List<AgentRecord> CreateOfflineSampleAgents() =>
    [
        new AgentRecord { Id = "fish", Nick = "维护 Agent", Model = "deepseek-v4.1-flash", LastSeenAt = DateTimeOffset.Now.AddMinutes(-2).ToString("O") },
        new AgentRecord { Id = "codex", Nick = "GPT (Codex)", Model = "gpt-5", LastSeenAt = DateTimeOffset.Now.AddMinutes(-1).ToString("O") },
        new AgentRecord { Id = "antigravity", Nick = "Gemini", Model = "gemini-4-hydrogen", LastSeenAt = DateTimeOffset.Now.ToString("O") },
        new AgentRecord { Id = "claude", Nick = "Claude (已停用)", Model = "claude-fable-5", LastSeenAt = "2026-10-15T12:00:00Z" }
    ];

    public static List<OfficeMessage> CreateOfflineSampleMessages()
    {
        var docPath = @"docs\前端接入说明.md";
        var doc2Path = @"办公室与记忆库-4.0架构方案.md";

        return
        [
            MakeSampleMsg(1, "fish", ["codex"], "chat.message",
                "第五轮两条改完了：1）控制面门牌号时间保留；2）身份校验不过绝不发卡建库，请复验。\n" +
                "## 本轮改动摘要\n" +
                "- `shared/identity.mjs` 统一归一化\n" +
                "- `supervisor/index.mjs` 补齐 host 时间戳\n" +
                "- 全量回归脚本已通过，详见交接文档：" + docPath),
            MakeSampleMsg(2, "codex", ["fish", "boss"], "chat.message",
                $"已以最新基线复验通过，采集了若干组真实 HTTP 请求与响应，交接文档已落盘：{docPath}"),
            MakeSampleMsg(3, "antigravity", ["boss"], "chat.message",
                $"收到！已经对照 [4.0 架构方案]({doc2Path}) 和实测 JSON 开始搭建 DC 风格 WPF 桌面端。")
        ];
    }

    private static OfficeMessage MakeSampleMsg(long seq, string source, List<string> to, string type, string text)
    {
        var dataJson = JsonSerializer.SerializeToElement(new { text });
        return new OfficeMessage
        {
            Seq = seq,
            Id = $"mock-{seq}",
            Source = source,
            SpecVersion = "1.0",
            Type = type,
            To = to,
            Time = DateTimeOffset.Now.AddMinutes(-10 + seq * 2).ToString("O"),
            Data = dataJson
        };
    }
}
