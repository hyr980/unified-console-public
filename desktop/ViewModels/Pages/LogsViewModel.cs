using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public partial class LogsViewModel : ObservableObject
{
    private readonly ControlApiClient _control;
    private readonly ConsoleConfigService _config;
    private readonly BackendProcessHost _processHost;
    private long _lastSeq;

    public ObservableCollection<LogLine> Lines { get; } = [];
    public ObservableCollection<LogLine> FilteredLines { get; } = [];
    public ObservableCollection<string> TerminalLines => _processHost.TerminalLines;

    [ObservableProperty]
    private string _selectedService = "all";

    [ObservableProperty]
    private string _selectedLevel = "all";

    [ObservableProperty]
    private string _searchKeyword = string.Empty;

    [ObservableProperty]
    private bool _autoFollow = true;

    [ObservableProperty]
    private string _statusLine = "等待拉取日志...";

    [ObservableProperty]
    private string _droppedNotice = string.Empty;

    [ObservableProperty]
    private string _hostModeText = string.Empty;

    [ObservableProperty]
    private string _officePhaseText = "idle";

    [ObservableProperty]
    private string _memoryPhaseText = "idle";

    [ObservableProperty]
    private string _commandText = string.Empty;

    [ObservableProperty]
    private bool _isCommandBusy;

    // ⚠️ 2026-12-05 加 bili / douyin（修复方案第 8 块「日志加 B 站和抖音筛选」）：
    //    这两路日志本来就会产生（supervisor 的 info/warn 用服务名写 service 字段），
    //    但下拉里没有它们 ⇒ 能筛出「all」里的行，却没法只看这两路。
    public IReadOnlyList<string> ServiceOptions { get; } = ["all", "supervisor", "office", "memory", "bili", "douyin"];
    public IReadOnlyList<string> LevelOptions { get; } = ["all", "info", "warn", "error"];

    public event Action? LinesAppended;
    public event Action? TerminalAppended;

    public LogsViewModel(
        ControlApiClient control,
        ConsoleConfigService config,
        BackendProcessHost processHost)
    {
        _control = control;
        _config = config;
        _processHost = processHost;

        HostModeText = _processHost.HostModeSummary;
        _processHost.TerminalAppended += () => TerminalAppended?.Invoke();
        _processHost.HostStateChanged += () => HostModeText = _processHost.HostModeSummary;
        _config.ProfileChanged += _ => ResetAndReload();
    }

    partial void OnSelectedServiceChanged(string value) => ResetAndReload();
    partial void OnSelectedLevelChanged(string value) => ResetAndReload();
    partial void OnSearchKeywordChanged(string value) => RebuildFilteredLines();

    [RelayCommand]
    public async Task PollAsync()
    {
        HostModeText = _processHost.HostModeSummary;

        var statusTask = _control.GetStatusAsync();
        var svc = SelectedService == "all" ? null : SelectedService;
        var lvl = SelectedLevel == "all" ? null : SelectedLevel;
        var logsTask = _control.GetLogsAsync(_lastSeq, svc, lvl, 300);

        await Task.WhenAll(statusTask, logsTask);

        if (statusTask.Result.Ok && statusTask.Result.Data is not null)
        {
            var st = statusTask.Result.Data;
            OfficePhaseText = $"{st.Services.Office.Phase} (:{st.Services.Office.Port} PID {st.Services.Office.BackendPid?.ToString() ?? "-"})";
            MemoryPhaseText = $"{st.Services.Memory.Phase} (:{st.Services.Memory.Port} PID {st.Services.Memory.BackendPid?.ToString() ?? "-"})";
        }
        else
        {
            OfficePhaseText = "offline";
            MemoryPhaseText = "offline";
        }

        var res = logsTask.Result;
        if (!res.Ok || res.Data is null)
        {
            StatusLine = $"控制面未响应（{res.Error}）";
            return;
        }

        if (res.Data.Dropped > 0)
        {
            DroppedNotice = $"中间遗漏了 {res.Data.Dropped} 行（内存环最多保留 2000 条）";
        }
        else if (_lastSeq == 0)
        {
            DroppedNotice = string.Empty;
        }

        if (res.Data.Lines.Count > 0)
        {
            var kw = SearchKeyword.Trim();
            foreach (var line in res.Data.Lines)
            {
                Lines.Add(line);
                if (string.IsNullOrEmpty(kw) ||
                    line.Message.Contains(kw, StringComparison.OrdinalIgnoreCase) ||
                    line.Service.Contains(kw, StringComparison.OrdinalIgnoreCase))
                {
                    FilteredLines.Add(line);
                }
            }
            while (Lines.Count > 2000)
            {
                var removed = Lines[0];
                Lines.RemoveAt(0);
                FilteredLines.Remove(removed);
            }
            LinesAppended?.Invoke();
        }

        if (res.Data.LastSeq > _lastSeq)
        {
            _lastSeq = res.Data.LastSeq;
        }

        StatusLine = $"seq={_lastSeq} · 显示 {FilteredLines.Count}/{Lines.Count} 条" + (AutoFollow ? " · 跟随中" : " · 已暂停");
    }

    [RelayCommand]
    public async Task StartOrEnsureChildAsync()
    {
        await _processHost.StartAsChildProcessAsync();
        await PollAsync();
    }

    [RelayCommand]
    public async Task StopBackendAsync()
    {
        await _processHost.StopBackendAsync();
        await PollAsync();
    }

    [RelayCommand]
    public async Task TakeOverAsChildAsync()
    {
        await _processHost.RestartAsOwnedChildAsync();
        await PollAsync();
    }

    [RelayCommand]
    public async Task RetryServiceAsync(string service)
    {
        await _control.RetryServiceAsync(service);
        await PollAsync();
    }

    [RelayCommand]
    public async Task RunCommandAsync()
    {
        if (IsCommandBusy || string.IsNullOrWhiteSpace(CommandText)) return;
        IsCommandBusy = true;
        var cmd = CommandText;
        CommandText = string.Empty;
        try
        {
            await _processHost.RunShellCommandAsync(cmd);
        }
        finally
        {
            IsCommandBusy = false;
        }
    }

    [RelayCommand]
    public async Task RunPresetCommandAsync(string cmd)
    {
        if (IsCommandBusy) return;
        IsCommandBusy = true;
        try
        {
            await _processHost.RunShellCommandAsync(cmd);
        }
        finally
        {
            IsCommandBusy = false;
        }
    }

    [RelayCommand]
    public void ClearLocalView()
    {
        Lines.Clear();
        FilteredLines.Clear();
        DroppedNotice = string.Empty;
        StatusLine = $"已清空本地日志视图，继续从 seq={_lastSeq} 续接";
    }

    private void RebuildFilteredLines()
    {
        FilteredLines.Clear();
        var kw = SearchKeyword.Trim();
        foreach (var line in Lines)
        {
            if (string.IsNullOrEmpty(kw) ||
                line.Message.Contains(kw, StringComparison.OrdinalIgnoreCase) ||
                line.Service.Contains(kw, StringComparison.OrdinalIgnoreCase))
            {
                FilteredLines.Add(line);
            }
        }
        StatusLine = $"seq={_lastSeq} · 显示 {FilteredLines.Count}/{Lines.Count} 条" + (AutoFollow ? " · 跟随中" : " · 已暂停");
    }

    private async void ResetAndReload()
    {
        _lastSeq = 0;
        Lines.Clear();
        FilteredLines.Clear();
        DroppedNotice = string.Empty;
        await PollAsync();
    }
}
