using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public sealed class MemorySearchHitVm
{
    public long Id { get; init; }
    public string Title { get; init; } = string.Empty;
    public string Category { get; init; } = string.Empty;
    public string Head { get; init; } = string.Empty;
    public string AuthorDisplay { get; init; } = "未记录作者";
    public string ScoreText { get; init; } = string.Empty;
    public bool Stale { get; init; }
}

public partial class MemoryViewModel : ObservableObject
{
    private readonly ControlApiClient _control;
    private readonly MemoryApiClient _memory;
    private readonly NavigationContextService _nav;
    private CancellationTokenSource? _detailCts;

    [ObservableProperty]
    private string _activeTab = "search"; // search | permanent | jobs

    [ObservableProperty]
    private ObservableCollection<string> _agentOptions = ["共享库", "fish", "codex", "antigravity", "new-agent"];

    [ObservableProperty]
    private string _selectedAgentContext = "共享库";

    [ObservableProperty]
    private string _selectedDomain = "memory"; // memory | handover

    [ObservableProperty]
    private string _searchQuery = string.Empty;

    [ObservableProperty]
    private ObservableCollection<MemoryCategorySummary> _categories = [];

    [ObservableProperty]
    private MemoryCategorySummary? _selectedCategory;

    [ObservableProperty]
    private ObservableCollection<MemorySearchHitVm> _searchResults = [];

    [ObservableProperty]
    private MemorySearchHitVm? _selectedHit;

    [ObservableProperty]
    private MemoryDetail? _selectedDetail;

    [ObservableProperty]
    private string _searchStatus = "输入关键词检索，或从左侧选择类目浏览";

    [ObservableProperty]
    private string _catalogPreview = string.Empty;

    [ObservableProperty]
    private bool _isCatalogOpen;

    [ObservableProperty]
    private ObservableCollection<AgentBucketMemo> _permanentMemos = [];

    [ObservableProperty]
    private AgentBucketMemo? _selectedPermanentMemo;

    [ObservableProperty]
    private ObservableCollection<AgentBucketVersion> _memoHistory = [];

    [ObservableProperty]
    private AgentBucketVersion? _selectedMemoVersion;

    [ObservableProperty]
    private string _historyStatus = string.Empty;

    [ObservableProperty]
    private string _permanentInjectText = string.Empty;

    [ObservableProperty]
    private string _permanentBudgetText = "请先选择具体 Agent";

    [ObservableProperty]
    private double _permanentBudgetRatio;

    [ObservableProperty]
    private string _permanentStatsSummary = string.Empty;

    [ObservableProperty]
    private string _permanentNotice = string.Empty;

    [ObservableProperty]
    private bool _isPermanentEmpty = true;

    [ObservableProperty]
    private bool _canOpenPermanentAccount;

    [ObservableProperty]
    private ObservableCollection<BackgroundJobItem> _backgroundJobs = [];

    [ObservableProperty]
    private BackgroundJobItem? _selectedJob;

    [ObservableProperty]
    private string _jobsStatus = string.Empty;

    public bool IsSearchTab => ActiveTab == "search";
    public bool IsPermanentTab => ActiveTab == "permanent";
    public bool IsJobsTab => ActiveTab == "jobs";

    public IReadOnlyList<string> DomainOptions { get; } = ["memory", "handover"];

    public event Action<string>? DetailBodyChanged;
    public event Action<string>? CatalogMarkdownChanged;

    public MemoryViewModel(
        ControlApiClient control,
        MemoryApiClient memory,
        NavigationContextService nav)
    {
        _control = control;
        _memory = memory;
        _nav = nav;

        _nav.AgentSelectionChanged += OnExternalAgentRequested;
    }

    private void OnExternalAgentRequested(string agentId)
    {
        if (!AgentOptions.Contains(agentId))
        {
            AgentOptions.Add(agentId);
        }
        SelectedAgentContext = agentId;
        if (_nav.RequestedMemoryTab == "permanent")
        {
            ActiveTab = "permanent";
            _nav.RequestedMemoryTab = null;
        }
    }

    partial void OnActiveTabChanged(string value)
    {
        OnPropertyChanged(nameof(IsSearchTab));
        OnPropertyChanged(nameof(IsPermanentTab));
        OnPropertyChanged(nameof(IsJobsTab));
        if (value == "jobs")
            RefreshJobsCommand.Execute(null);
    }

    [RelayCommand]
    private async Task RefreshJobsAsync()
    {
        JobsStatus = "正在读取任务…";
        var selectedId = SelectedJob?.JobId;
        var result = await _memory.ListMaintenanceTasksAsync();
        if (!result.Ok || result.Data is null)
        {
            BackgroundJobs.Clear();
            SelectedJob = null;
            JobsStatus = $"读取维护任务失败：{result.Error}";
            return;
        }

        BackgroundJobs = new(result.Data.Tasks.Select(task => new BackgroundJobItem
        {
            JobId = task.Id,
            Kind = task.Kind,
            Status = task.State switch
            {
                "claimable" => "待领取",
                "in_progress" => "进行中",
                "pending_apply" => "待应用",
                "done" => "已完成",
                "failed" => "失败",
                "cancelled" => "已取消",
                _ => task.State,
            },
            ClaimedBy = task.LeaseOwner ?? "—",
            CreatedAt = DateTimeOffset.FromUnixTimeMilliseconds(task.CreatedAt).ToLocalTime().ToString("yyyy-MM-dd HH:mm:ss"),
            Summary = $"{(task.Kind == "dream" ? "做梦" : "消化")} · {task.Total} 条候选",
            OutputDetail = task.Error ?? (task.Result.ValueKind is JsonValueKind.Null or JsonValueKind.Undefined
                ? "暂无提交结果"
                : JsonSerializer.Serialize(task.Result, new JsonSerializerOptions { WriteIndented = true })),
        }));
        SelectedJob = BackgroundJobs.FirstOrDefault(job => job.JobId == selectedId) ?? BackgroundJobs.FirstOrDefault();
        JobsStatus = BackgroundJobs.Count == 0 ? "暂无维护任务" : $"显示最近 {BackgroundJobs.Count} 条任务";
    }

    partial void OnSelectedAgentContextChanged(string value)
    {
        SelectedPermanentMemo = null;
        PermanentMemos.Clear();
        _ = LoadPermanentLayerForSelectedAgentAsync();
    }

    partial void OnSelectedPermanentMemoChanged(AgentBucketMemo? value)
    {
        MemoHistory.Clear();
        SelectedMemoVersion = null;
        HistoryStatus = string.Empty;
        if (value is not null) _ = LoadMemoHistoryAsync(value, SelectedAgentContext);
    }

    private async Task LoadMemoHistoryAsync(AgentBucketMemo memo, string agentId)
    {
        HistoryStatus = "正在读取历史版本…";
        var result = await _memory.GetAgentBucketVersionsAsync(agentId, memo.Id);
        if (memo != SelectedPermanentMemo || agentId != SelectedAgentContext) return;
        if (!result.Ok || result.Data is null)
        {
            HistoryStatus = $"读取历史失败：{result.Error}";
            return;
        }
        MemoHistory = new(result.Data.History);
        HistoryStatus = $"当前第 {result.Data.Current?.Version} 版，保留 {MemoHistory.Count} 个历史版本";
    }

    [RelayCommand]
    private async Task RestoreMemoVersionAsync()
    {
        if (SelectedPermanentMemo is not { } memo || SelectedMemoVersion is not { } version) return;
        var agentId = SelectedAgentContext;
        if (System.Windows.MessageBox.Show(
            $"把「{agentId}」的条目 #{memo.Id} 恢复为第 {version.Version} 版的内容？这会产生一个新版本。",
            "恢复永久层条目", System.Windows.MessageBoxButton.YesNo,
            System.Windows.MessageBoxImage.Question, System.Windows.MessageBoxResult.No) != System.Windows.MessageBoxResult.Yes)
            return;
        var status = await _control.GetStatusAsync();
        if (agentId != SelectedAgentContext || memo != SelectedPermanentMemo) return;
        if (!status.Ok || string.IsNullOrWhiteSpace(status.Data?.DataRoot))
        {
            HistoryStatus = "无法确认当前控制台实例，恢复未执行。";
            return;
        }
        var result = await _memory.RestoreAgentBucketVersionAsync(agentId, memo.Id, version.Version, status.Data.DataRoot);
        if (agentId != SelectedAgentContext) return;
        if (!result.Ok)
        {
            HistoryStatus = $"恢复失败：{result.Error}";
            return;
        }
        await LoadPermanentLayerForSelectedAgentAsync();
        if (agentId != SelectedAgentContext) return;
        SelectedPermanentMemo = PermanentMemos.FirstOrDefault(item => item.Id == memo.Id);
        PermanentNotice = $"条目 #{memo.Id} 已从第 {version.Version} 版恢复，当前内容已刷新。";
    }

    partial void OnSelectedDomainChanged(string value) => _ = LoadCategoriesAsync();

    partial void OnSelectedCategoryChanged(MemoryCategorySummary? value)
    {
        if (value is not null)
        {
            _ = LoadCategoryItemsAsync(value.Category);
        }
    }

    partial void OnSelectedHitChanged(MemorySearchHitVm? value)
    {
        if (value is not null)
        {
            _ = LoadDetailAsync(value.Id);
        }
    }

    [RelayCommand]
    public void SwitchTab(string tab) => ActiveTab = tab;

    [RelayCommand]
    public async Task InitializeAsync()
    {
        if (!string.IsNullOrWhiteSpace(_nav.SelectedAgentId))
        {
            OnExternalAgentRequested(_nav.SelectedAgentId);
        }

        var agentsRes = await _control.GetAgentsAsync();
        if (agentsRes.Ok && agentsRes.Data is not null)
        {
            var opts = new List<string> { "共享库" };
            foreach (var a in agentsRes.Data.Agents)
            {
                if (!opts.Contains(a.Id, StringComparer.OrdinalIgnoreCase))
                {
                    opts.Add(a.Id);
                }
            }
            if (!opts.Contains("new-agent")) opts.Add("new-agent");

            var prev = SelectedAgentContext;
            AgentOptions = new ObservableCollection<string>(opts);
            SelectedAgentContext = opts.Contains(prev) ? prev : "共享库";
        }

        await LoadPermanentLayerForSelectedAgentAsync();
        await LoadCategoriesAsync();
    }

    [RelayCommand]
    public async Task LoadCategoriesAsync()
    {
        var res = await _memory.ListCategoriesAsync(SelectedDomain);
        if (!res.Ok || res.Data is null)
        {
            SearchStatus = $"记忆库暂不可达（{res.Error}）";
            Categories.Clear();
            return;
        }

        Categories = new ObservableCollection<MemoryCategorySummary>(res.Data.Categories);
        SearchStatus = $"域 {SelectedDomain} 共 {Categories.Count} 个类目";
        if (Categories.Count > 0 && string.IsNullOrWhiteSpace(SearchQuery))
        {
            SelectedCategory = Categories[0];
        }
    }

    [RelayCommand]
    public async Task SearchAsync()
    {
        var q = SearchQuery.Trim();
        if (string.IsNullOrWhiteSpace(q))
        {
            if (SelectedCategory is not null)
            {
                await LoadCategoryItemsAsync(SelectedCategory.Category);
            }
            return;
        }

        SearchStatus = "正在检索...";
        var res = await _memory.RecallAsync(q, 20, SelectedDomain);
        if (!res.Ok || res.Data is null)
        {
            SearchStatus = $"检索失败：{res.Error}";
            return;
        }

        var list = res.Data.Items.Select(i => new MemorySearchHitVm
        {
            Id = i.Id,
            Title = i.Title,
            Category = i.Category,
            Head = i.Head,
            AuthorDisplay = i.AuthorDisplay,
            ScoreText = $"score {i.Score:F3}",
            Stale = i.Stale
        }).ToList();

        SearchResults = new ObservableCollection<MemorySearchHitVm>(list);
        SearchStatus = $"命中 {list.Count} 条 · 耗时 {res.Data.TookMs} ms · 模式 {res.Data.Mode}";
        if (list.Count > 0)
        {
            SelectedHit = list[0];
        }
    }

    private async Task LoadCategoryItemsAsync(string category)
    {
        var res = await _memory.ListCategoryItemsAsync(category, 50, SelectedDomain);
        if (!res.Ok || res.Data is null)
        {
            SearchStatus = $"读取类目失败：{res.Error}";
            return;
        }

        var list = res.Data.Items.Select(i => new MemorySearchHitVm
        {
            Id = i.Id,
            Title = i.Title,
            Category = i.Category,
            Head = i.Summary,
            AuthorDisplay = "（点开详情查看署名）",
            ScoreText = i.Mtime ?? string.Empty
        }).ToList();

        SearchResults = new ObservableCollection<MemorySearchHitVm>(list);
        SearchStatus = $"类目「{category}」共 {list.Count} 条";
        if (list.Count > 0)
        {
            SelectedHit = list[0];
        }
    }

    private async Task LoadDetailAsync(long id)
    {
        _detailCts?.Cancel();
        _detailCts = new CancellationTokenSource();
        var ct = _detailCts.Token;

        var res = await _memory.GetDetailAsync(id, ct);
        if (ct.IsCancellationRequested) return;

        if (res.Ok && res.Data is not null)
        {
            SelectedDetail = res.Data;
            DetailBodyChanged?.Invoke(res.Data.BodyWithAttachments ?? res.Data.Body);
        }
        else
        {
            SelectedDetail = null;
            DetailBodyChanged?.Invoke($"读取详情失败：{res.Error}");
        }
    }

    [RelayCommand]
    public async Task PreviewCatalogAsync()
    {
        var res = await _memory.PreviewCatalogAsync(full: true);
        if (res.Ok && res.Data is not null)
        {
            CatalogPreview = res.Data.Preview;
            IsCatalogOpen = true;
            CatalogMarkdownChanged?.Invoke(CatalogPreview);
        }
        else
        {
            SearchStatus = $"索引预览失败：{res.Error}";
        }
    }

    [RelayCommand]
    public void CloseCatalog() => IsCatalogOpen = false;

    [RelayCommand]
    public async Task LoadPermanentLayerForSelectedAgentAsync()
    {
        if (SelectedAgentContext == "共享库" || string.IsNullOrWhiteSpace(SelectedAgentContext))
        {
            PermanentMemos.Clear();
            SelectedPermanentMemo = null;
            PermanentInjectText = string.Empty;
            PermanentStatsSummary = string.Empty;
            IsPermanentEmpty = true;
            CanOpenPermanentAccount = false;
            PermanentBudgetText = "请从上方选择具体 Agent 查看其独立永久层";
            PermanentBudgetRatio = 0;
            PermanentNotice = "共享库不对应单一 Agent 的永久层；切换为 fish / codex / antigravity 可从后端实时读取该 Agent 的永久层（/bucket/agent/*）。";
            return;
        }

        var agentId = SelectedAgentContext;
        CanOpenPermanentAccount = true;
        PermanentNotice = $"正在读取「{agentId}」永久层...";

        var statsTask = _memory.GetAgentBucketStatsAsync(agentId);
        var injectTask = _memory.GetAgentBucketInjectAsync(agentId);
        var listTask = _memory.GetAgentBucketListAsync(agentId);

        await Task.WhenAll(statsTask, injectTask, listTask);
        if (agentId != SelectedAgentContext) return;

        if (!listTask.Result.Ok && !statsTask.Result.Ok && !injectTask.Result.Ok)
        {
            PermanentMemos.Clear();
            PermanentInjectText = string.Empty;
            PermanentStatsSummary = "记忆库未连接或该账户尚未开通永久层";
            IsPermanentEmpty = true;
            PermanentBudgetText = "0 / 2400 字";
            PermanentBudgetRatio = 0;
            PermanentNotice = $"读取失败：{listTask.Result.Error ?? statsTask.Result.Error}";
            return;
        }

        var stats = statsTask.Result.Data;
        var inject = injectTask.Result.Data;
        var items = listTask.Result.Data?.Items ?? [];

        PermanentMemos = new ObservableCollection<AgentBucketMemo>(items);
        SelectedPermanentMemo = items.FirstOrDefault();
        PermanentInjectText = inject?.Text ?? string.Empty;

        var chars = inject?.Chars ?? 0;
        var cap = inject?.Cap ?? 0;
        PermanentBudgetText = cap > 0
            ? $"{chars} / {cap} 字（已保留 {inject?.Kept ?? 0} 条，超预算跳过 {inject?.Dropped ?? 0} 条）"
            : "注入预算不可用";
        PermanentBudgetRatio = cap > 0 ? Math.Min(100, chars * 100.0 / cap) : 0;
        PermanentStatsSummary = stats is not null
            ? $"库统计：共 {stats.Total} 条 · 生效 {stats.Active} · 已替代 {stats.Superseded}"
            : $"条目数：{items.Count}";

        IsPermanentEmpty = items.Count == 0 && string.IsNullOrWhiteSpace(PermanentInjectText);
        PermanentNotice = IsPermanentEmpty
            ? $"Agent「{agentId}」的永久层当前为空（仍可正常使用共享记忆检索；若需管理端代建库，可点右侧「初始化永久层」）。"
            : $"正在查看「{agentId}」的永久层。";
    }

    [RelayCommand]
    public async Task InitializeAgentAccountAsync()
    {
        if (SelectedAgentContext == "共享库" || string.IsNullOrWhiteSpace(SelectedAgentContext)) return;

        var statusRes = await _control.GetStatusAsync();
        var dataRoot = !string.IsNullOrWhiteSpace(statusRes.Data?.DataRoot)
            ? statusRes.Data!.DataRoot
            : Path.Combine(Directory.GetCurrentDirectory(), ".dev", "data");

        var res = await _memory.OpenAccountPermanentLayerAsync(SelectedAgentContext, dataRoot);
        PermanentNotice = res.Ok
            ? $"已为「{SelectedAgentContext}」执行 /account/open：{res.Data}"
            : $"开通永久层失败：{res.Error}";

        await LoadPermanentLayerForSelectedAgentAsync();
    }
}
