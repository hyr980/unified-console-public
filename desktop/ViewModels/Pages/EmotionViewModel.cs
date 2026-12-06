using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

/// <summary>
/// 情绪页。**2026-11-19 起读真接口**（原来是纯 Mock）。
///
/// ⚠️ 改了什么：`LoadEmotion()` 原来是同步的 `_mock.GetEmotion(...)`，每页都是假数据；
///    现在改成 `async` 打 `/emotion2/state?agent=`（管理员视角，带内部凭条）。
///
/// ⚠️ **保留了 Mock 兜底，但降级必须让人看见**：
///    后端连不上 / 凭条读不到时仍显示 Mock，但 `DataSourceHint` 会明说"这是假数据、真接口为什么没读成"。
///    原来那种"看着像真数据其实全是编的"是最坏的一种错 —— 我自己就被骗过（以为端点在用）。
///
/// ⚠️ 「情绪注入设置」那一块**仍是 Mock**：后端没有读写那个开关的接口
///    （`injectMood` 在宿主插件配置里，不在记忆库里）。所以保存仍然只改内存 + 明说没落盘。
/// </summary>
public partial class EmotionViewModel : ObservableObject
{
    private readonly ControlApiClient _control;
    private readonly MemoryApiClient _memory;
    private readonly MockDataService _mock;
    private readonly NavigationContextService _nav;
    private readonly ConsoleConfigService _config;

    [ObservableProperty]
    private ObservableCollection<string> _agentOptions = [];

    [ObservableProperty]
    private string _selectedAgentId = "fish";

    [ObservableProperty]
    private EmotionSnapshot? _currentSnapshot;

    [ObservableProperty]
    private bool _isEmptyState;

    [ObservableProperty]
    private bool _enableInjection = true;

    [ObservableProperty]
    private double _sensitivity = 0.6;

    [ObservableProperty]
    private string _saveMessage = string.Empty;

    /// <summary>数据从哪来的：真接口 / Mock 兜底 + 原因。**空状态和假数据必须分得开。**</summary>
    [ObservableProperty]
    private string _dataSourceHint = string.Empty;

    [ObservableProperty]
    private bool _isLoading;

    /// <summary>真接口的原始返回。Mock 兜底时为 null。</summary>
    [ObservableProperty]
    private EmotionStateResponse? _liveState;

    public EmotionViewModel(
        ControlApiClient control,
        MemoryApiClient memory,
        MockDataService mock,
        NavigationContextService nav,
        ConsoleConfigService config)
    {
        _control = control;
        _memory = memory;
        _mock = mock;
        _nav = nav;
        _config = config;
        _nav.AgentSelectionChanged += OnAgentSelected;
    }

    private void OnAgentSelected(string agentId)
    {
        if (!AgentOptions.Contains(agentId))
        {
            AgentOptions.Add(agentId);
        }
        SelectedAgentId = agentId;
    }

    partial void OnSelectedAgentIdChanged(string value)
    {
        // ⚠️ async void 只在"属性变化"这种必然发生的场合用；内部整段 try/catch 兜住。
        _ = LoadEmotionAsync();
    }

    [RelayCommand]
    public async Task InitializeAsync()
    {
        if (!string.IsNullOrWhiteSpace(_nav.SelectedAgentId))
        {
            OnAgentSelected(_nav.SelectedAgentId);
        }

        // 下拉框优先用**有情绪记录**的那几个（真接口），拿不到再退回控制面的 agent 清单。
        var emo = await _memory.GetEmotionAgentsAsync();
        var opts = new List<string>();
        if (emo.Ok && emo.Data is not null)
        {
            opts.AddRange(emo.Data.Agents.Select(a => a.AgentId).Where(a => !string.IsNullOrWhiteSpace(a)));
        }
        if (opts.Count == 0)
        {
            var res = await _control.GetAgentsAsync();
            if (res.Ok && res.Data is not null)
            {
                opts.AddRange(res.Data.Agents.Select(a => a.Id).Distinct(StringComparer.OrdinalIgnoreCase));
            }
        }
        if (opts.Count == 0) opts.Add("fish");
        if (!opts.Contains("new-agent", StringComparer.OrdinalIgnoreCase)) opts.Add("new-agent");

        var prev = SelectedAgentId;
        AgentOptions = new ObservableCollection<string>(opts.Distinct(StringComparer.OrdinalIgnoreCase));
        SelectedAgentId = opts.Contains(prev) ? prev : opts[0];

        await LoadEmotionAsync();
    }

    [RelayCommand]
    public async Task RefreshAsync() => await LoadEmotionAsync();

    private async Task LoadEmotionAsync()
    {
        if (IsLoading) return;
        IsLoading = true;
        try
        {
            SaveMessage = string.Empty;
            var agentId = SelectedAgentId;

            // 「new-agent」是占位项，不是真 agent —— 别拿它去打接口（会造出一个空库文件）。
            if (string.Equals(agentId, "new-agent", StringComparison.OrdinalIgnoreCase))
            {
                ApplyEmpty("这是占位项，不是真实 Agent。选一个真的有情绪记录的看。");
                return;
            }

            var root = _config.Current.EffectiveDataRoot;
            var res = await _memory.GetEmotionStateAsync(agentId, 3, root);

            if (!res.Ok || res.Data is null)
            {
                // ⚠️ 降级成 Mock，但**必须说出来**。
                var mockSnap = _mock.GetEmotion(agentId);
                CurrentSnapshot = mockSnap;
                LiveState = null;
                IsEmptyState = mockSnap is null;
                DataSourceHint = mockSnap is null
                    ? $"读不到真接口，也没有 Mock 可显示：{res.Error}"
                    : $"⚠️ 这是 Mock 假数据。真接口没读成：{res.Error}";
                EnableInjection = mockSnap?.EnableInjection ?? true;
                Sensitivity = mockSnap?.Sensitivity ?? 0.5;
                return;
            }

            var d = res.Data;
            if (!d.Ok)
            {
                ApplyEmpty($"后端回了失败：{d.Error ?? "没给原因"}");
                return;
            }

            if (d.Empty)
            {
                ApplyEmpty(d.Note ?? "这个 Agent 还没有任何情绪记录（不是读不到）。");
                return;
            }

            LiveState = d;
            CurrentSnapshot = MapToSnapshot(d);
            IsEmptyState = false;
            DataSourceHint = "真接口 · /emotion2/state";
            // 后端没有这两个开关的读写接口 ⇒ 保持默认值，并让用户知道这不是从后端读来的。
            EnableInjection = true;
            Sensitivity = 0.5;
        }
        catch (Exception ex)
        {
            ApplyEmpty($"读情绪时出错：{ex.Message}");
        }
        finally
        {
            IsLoading = false;
        }
    }

    private void ApplyEmpty(string hint)
    {
        CurrentSnapshot = null;
        LiveState = null;
        IsEmptyState = true;
        DataSourceHint = hint;
        EnableInjection = true;
        Sensitivity = 0.5;
    }

    /// <summary>
    /// 把 `/emotion2/state` 的返回折成页面要的形状。
    ///
    /// ⚠️ 折的时候**谁是谁要分清**：
    ///   · Timeline 用 `episodes.items`（**我的**情绪片段），不是 `userEpisodes`（我替用户感到的）
    ///   · Valence/Arousal 取 `va`（当前活跃情绪），不是 `mood.v/a`（心境底色，慢变量）
    ///     这两个数在界面上并排显示会互相打架：`va` 是"现在这样"，`mood` 是"底子"。
    /// </summary>
    private static EmotionSnapshot MapToSnapshot(EmotionStateResponse d)
    {
        var items = d.Episodes?.Items ?? new List<EmotionEpisodeDto>();
        var timeline = items
            .Take(12)
            .Select(e => new EmotionTimelineEntry
            {
                Time = FormatAge(e.AgeH),
                Mood = $"{e.Zh ?? e.En ?? "?"}（{e.Intensity:F2}）",
                Trigger = e.CauseZh ?? e.SourceText ?? string.Empty,
            })
            .ToList();

        var labels = (d.Labels ?? new List<EmotionLabelDto>())
            .Where(l => l.Weight > 0.01)
            .Take(3)
            .Select(l => $"{l.Zh}（{l.Weight:F2}）");

        var note = string.Join("、", labels);
        if (d.AgeMinutes is double mins && mins >= 0)
        {
            note = string.IsNullOrEmpty(note) ? $"最近一轮 {FormatAge(mins / 60.0)}" : $"{note} ｜ 最近一轮 {FormatAge(mins / 60.0)}";
        }

        return new EmotionSnapshot
        {
            AgentId = d.AgentId,
            MoodLabel = d.Mood?.Label ?? "（无心境读数）",
            Valence = d.Va?.Valence ?? 0,
            Arousal = d.Va?.Arousal ?? 0,
            Note = note,
            Timeline = timeline,
            EnableInjection = true,
            Sensitivity = 0.5,
        };
    }

    private static string FormatAge(double hours)
    {
        if (hours < 0 || double.IsNaN(hours)) return "-";
        if (hours < 1) return $"{(int)Math.Round(hours * 60)} 分钟前";
        if (hours < 24) return $"{hours:F1} 小时前";
        return $"{hours / 24:F1} 天前";
    }

    [RelayCommand]
    public void SaveSettings()
    {
        if (CurrentSnapshot is not null)
        {
            CurrentSnapshot.EnableInjection = EnableInjection;
            CurrentSnapshot.Sensitivity = Sensitivity;
        }
        // ⚠️ 说真话：后端没有这个开关的接口，本次只改内存、没落盘。
        SaveMessage = $"已改「{SelectedAgentId}」的注入设置（只在本页生效，没落盘）—— 后端还没有读写这个开关的接口。";
    }
}


