using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.Views.Pages;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public sealed class OverviewAgentItem
{
    public string Id { get; init; } = string.Empty;
    public string DisplayName { get; init; } = string.Empty;
    public string Model { get; init; } = string.Empty;
    public string HostsSummary { get; init; } = string.Empty;
    public string OfficeBindingSummary { get; init; } = "未绑定";
    public string McpStatusText { get; init; } = "未知（待统一指标）";
    public bool IsBound { get; init; }
}

public partial class OverviewViewModel : ObservableObject
{
    private readonly ConsoleConfigService _config;
    private readonly ControlApiClient _control;
    private readonly OfficeApiClient _office;
    private readonly MemoryApiClient _memory;
    private readonly NavigationContextService _nav;

    [ObservableProperty]
    private string _environmentBanner = string.Empty;

    [ObservableProperty]
    private string _controlPhaseText = "未连接";

    [ObservableProperty]
    private string _controlDetailText = "尚未探测到控制面";

    [ObservableProperty]
    private bool _isControlOnline;

    [ObservableProperty]
    private string _officePhase = "idle";

    [ObservableProperty]
    private string _officeStatusDetail = "等待探活";

    [ObservableProperty]
    private string _officeError = string.Empty;

    [ObservableProperty]
    private string _memoryPhase = "idle";

    [ObservableProperty]
    private string _memoryStatusDetail = "等待探活";

    [ObservableProperty]
    private string _memoryError = string.Empty;

    [ObservableProperty]
    private string _actionMessage = string.Empty;

    [ObservableProperty]
    private bool _isBusy;

    [ObservableProperty]
    private string _dataRootText = string.Empty;

    [ObservableProperty]
    private ObservableCollection<OverviewAgentItem> _agents = [];

    public OverviewViewModel(
        ConsoleConfigService config,
        ControlApiClient control,
        OfficeApiClient office,
        MemoryApiClient memory,
        NavigationContextService nav)
    {
        _config = config;
        _control = control;
        _office = office;
        _memory = memory;
        _nav = nav;

        UpdateEnvBanner();
        _config.ProfileChanged += _ => UpdateEnvBanner();
    }

    private void UpdateEnvBanner()
    {
        var p = _config.Current;
        var mode = p.Preset switch
        {
            EnvironmentPreset.Development => "开发实例",
            EnvironmentPreset.Production => "生产实例",
            _ => "自定义实例"
        };
        EnvironmentBanner = $"{mode}  ·  控制面 :{p.ControlPort}  |  办公室 :{p.OfficePort}  |  记忆库 :{p.MemoryPort}";
        DataRootText = p.EffectiveDataRoot;
    }

    [RelayCommand]
    public async Task RefreshAsync()
    {
        UpdateEnvBanner();

        var statusTask = _control.GetStatusAsync();
        var agentsTask = _control.GetAgentsAsync();
        var bindingsTask = _control.GetBindingsAsync();
        var officeHealthTask = _office.CheckHealthAsync();
        var memoryHealthTask = _memory.CheckHealthAsync();

        await Task.WhenAll(statusTask, agentsTask, bindingsTask, officeHealthTask, memoryHealthTask);

        var statusRes = statusTask.Result;
        if (statusRes.Ok && statusRes.Data is not null)
        {
            ApplyStatus(statusRes.Data);
        }
        else
        {
            IsControlOnline = false;
            ControlPhaseText = "已断开";
            ControlDetailText = statusRes.Error ?? "无法连接到控制面 /status";

            OfficePhase = officeHealthTask.Result ? "ready (外部)" : "offline";
            OfficeStatusDetail = officeHealthTask.Result
                ? $"端口 {_config.Current.OfficePort} 独立响应中（未经当前控制面托管）"
                : $"端口 {_config.Current.OfficePort} 无响应";
            OfficeError = string.Empty;

            MemoryPhase = memoryHealthTask.Result ? "ready (外部)" : "offline";
            MemoryStatusDetail = memoryHealthTask.Result
                ? $"端口 {_config.Current.MemoryPort} 独立响应中（未经当前控制面托管）"
                : $"端口 {_config.Current.MemoryPort} 无响应";
            MemoryError = string.Empty;
        }

        var bindingMap = (bindingsTask.Result.Data?.Bindings ?? [])
            .Where(b => b.Purpose == "office")
            .ToDictionary(b => b.AgentId, StringComparer.OrdinalIgnoreCase);

        var nextAgents = new List<OverviewAgentItem>();
        foreach (var a in agentsTask.Result.Data?.Agents ?? [])
        {
            bindingMap.TryGetValue(a.Id, out var binding);
            var hosts = a.Hosts is { Count: > 0 }
                ? string.Join(", ", a.Hosts.Keys)
                : (string.IsNullOrWhiteSpace(a.HostName) ? "暂无端点" : a.HostName!);

            nextAgents.Add(new OverviewAgentItem
            {
                Id = a.Id,
                DisplayName = a.DisplayName,
                Model = string.IsNullOrWhiteSpace(a.Model) ? "-" : a.Model!,
                HostsSummary = hosts,
                IsBound = binding is not null,
                OfficeBindingSummary = binding is not null
                    ? $"已绑 {ShortSession(binding.SessionId)} (v{binding.Version})"
                    : "未绑定（点进办公室可绑定）"
            });
        }

        Agents = new ObservableCollection<OverviewAgentItem>(nextAgents);
    }

    private void ApplyStatus(SupervisorStatus st)
    {
        IsControlOnline = true;
        ControlPhaseText = st.AllReady ? "全部就绪" : "部分可用 / 托管中";
        var up = TimeSpan.FromMilliseconds(st.UptimeMs);
        ControlDetailText = $"实例 {st.InstanceId}  ·  运行 {up:hh\\:mm\\:ss}";
        if (!string.IsNullOrWhiteSpace(st.DataRoot))
        {
            DataRootText = st.DataRoot;
        }

        OfficePhase = st.Services.Office.Phase;
        OfficeStatusDetail = FormatServiceDetail(st.Services.Office);
        OfficeError = st.Services.Office.LastError;

        MemoryPhase = st.Services.Memory.Phase;
        MemoryStatusDetail = FormatServiceDetail(st.Services.Memory);
        MemoryError = st.Services.Memory.LastError;
    }

    private static string FormatServiceDetail(ServiceStatus svc)
    {
        var pidText = svc.BackendPid.HasValue ? $"后端 PID {svc.BackendPid}" : "后端 PID -";
        var shellPidText = svc.Pid.HasValue ? $"壳 {svc.Pid}" : "壳 -";
        return $"端口 {svc.Port} · {pidText} ({shellPidText}) · 连续失败 {svc.Failures} · 累计重启 {svc.TotalRestarts}";
    }

    [RelayCommand]
    public async Task EnsureServicesAsync()
    {
        if (IsBusy) return;
        IsBusy = true;
        ActionMessage = "正在探活并确保托管与两路后端启动（记忆库冷启动可能需要十余秒）...";
        try
        {
            var res = await _control.EnsureAsync();
            if (res.Ok && res.Data is not null)
            {
                ApplyStatus(res.Data);
                ActionMessage = res.Data.AllReady ? "两路后端已全部就绪。" : "托管已响应，部分服务仍在启动或需重试。";
            }
            else
            {
                ActionMessage = $"启动失败：{res.Error}";
            }
            await RefreshAsync();
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task StopAllServicesAsync()
    {
        if (IsBusy) return;
        IsBusy = true;
        ActionMessage = "正在停止两路后端（托管进程保留监听以便随时恢复）...";
        try
        {
            var res = await _control.StopAllAsync();
            ActionMessage = res.Ok ? "已停止两路服务（关闭本窗口也不会杀后台）。" : $"停止失败：{res.Error}";
            await RefreshAsync();
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task RetryServiceAsync(string service)
    {
        if (IsBusy) return;
        IsBusy = true;
        ActionMessage = $"正在单路重试 {service}...";
        try
        {
            var res = await _control.RetryServiceAsync(service);
            ActionMessage = res.Ok ? $"已触发 {service} 重试。" : $"重试 {service} 失败：{res.Error}";
            await RefreshAsync();
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public void OpenOfficeBinding(string? agentId)
    {
        if (!string.IsNullOrWhiteSpace(agentId))
        {
            _nav.NavigateToOfficeMember(agentId, typeof(OfficePage));
        }
        else
        {
            _nav.NavigateToPage(typeof(OfficePage));
        }
    }

    [RelayCommand]
    public void OpenAgentPermanentLayer(string agentId)
    {
        if (!string.IsNullOrWhiteSpace(agentId))
        {
            _nav.NavigateToAgentMemory(agentId, typeof(MemoryPage));
        }
    }

    private static string ShortSession(string s) => s.Length > 18 ? s[..16] + "…" : s;
}
