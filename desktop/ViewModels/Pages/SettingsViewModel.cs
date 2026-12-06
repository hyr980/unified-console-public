using System.Text.Json;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;
using Wpf.Ui.Appearance;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public partial class BiliSwitchRow : ObservableObject
{
    public string Key { get; init; } = string.Empty;
    public string Label { get; init; } = string.Empty;
    public string What { get; init; } = string.Empty;

    [ObservableProperty]
    private bool _isEnabled;
}

public partial class SettingsViewModel : ObservableObject
{
    private readonly ConsoleConfigService _config;
    private readonly ControlApiClient _control;
    private readonly BiliApiClient _bili;
    private readonly MockDataService _mock;

    [ObservableProperty]
    private string _selectedPreset = "Development";

    [ObservableProperty]
    private int _controlPort = 29395;

    [ObservableProperty]
    private int _officePort = 27887;

    [ObservableProperty]
    private int _memoryPort = 29391;

    [ObservableProperty]
    private int _biliPort = 29394;

    [ObservableProperty]
    private int _douyinPort = 29396;

    [ObservableProperty]
    private ObservableCollection<BiliSwitchRow> _biliSwitches = [];

    [ObservableProperty]
    private string _biliConfigStatus = "未加载";

    [ObservableProperty]
    private bool _isBiliConfigLoading;

    [ObservableProperty]
    private string _repoRoot = string.Empty;

    [ObservableProperty]
    private string _dataRoot = string.Empty;

    [ObservableProperty]
    private string _nodeExecutable = "node";

    [ObservableProperty]
    private string _officeUiToken = string.Empty;

    [ObservableProperty]
    private bool _useDarkTheme = true;

    [ObservableProperty]
    private bool _useMockFallbackWhenOffline = true;

    [ObservableProperty]
    private string _connectionSaveStatus = string.Empty;

    // ── Per-Agent Closing Reminder (Mock) ──
    [ObservableProperty]
    private ObservableCollection<string> _agentOptions = ["fish", "codex", "antigravity"];

    [ObservableProperty]
    private string _selectedAgentId = "fish";

    [ObservableProperty]
    private bool _reminderEnabled = true;

    [ObservableProperty]
    private int _toolCallThreshold = 12;

    [ObservableProperty]
    private int _cooldownMinutes = 15;

    [ObservableProperty]
    private bool _includeHandoffPrompt = true;

    [ObservableProperty]
    private string _maintenanceWorkspace = string.Empty;

    [ObservableProperty]
    private string _closingSaveStatus = string.Empty;

    public IReadOnlyList<string> PresetOptions { get; } = ["Development", "Production", "Custom"];

    public SettingsViewModel(
        ConsoleConfigService config,
        ControlApiClient control,
        BiliApiClient bili,
        MockDataService mock)
    {
        _config = config;
        _control = control;
        _bili = bili;
        _mock = mock;

        LoadFromConfig(_config.Current);
        LoadAgentClosingConfig();
    }

    partial void OnUseDarkThemeChanged(bool value)
    {
        ApplicationThemeManager.Apply(value ? ApplicationTheme.Dark : ApplicationTheme.Light);
    }

    partial void OnSelectedAgentIdChanged(string value) => LoadAgentClosingConfig();

    private void LoadFromConfig(ConsoleProfile p)
    {
        SelectedPreset = p.Preset.ToString();
        ControlPort = p.ControlPort;
        OfficePort = p.OfficePort;
        MemoryPort = p.MemoryPort;
        BiliPort = p.BiliPort;
        DouyinPort = p.DouyinPort;
        RepoRoot = p.RepoRoot;
        DataRoot = p.DataRoot;
        NodeExecutable = p.NodeExecutable;
        OfficeUiToken = p.OfficeUiToken;
        UseDarkTheme = p.UseDarkTheme;
        UseMockFallbackWhenOffline = p.UseMockFallbackWhenOffline;
    }

    [RelayCommand]
    public async Task SwitchToDevelopmentPresetAsync()
    {
        var saved = _config.ApplyPreset(EnvironmentPreset.Development);
        LoadFromConfig(_config.Current);
        ConnectionSaveStatus = saved
            ? "已切换到开发实例（29395 / 27887 / 29391 / 29394，.dev/data），客户端已重建。"
            : $"已切换到开发实例，但配置写入磁盘失败（{_config.LastSaveError}）。";
        await RefreshBiliConfigAsync();
    }

    [RelayCommand]
    public async Task SwitchToProductionPresetAsync()
    {
        var saved = _config.ApplyPreset(EnvironmentPreset.Production);
        LoadFromConfig(_config.Current);
        ConnectionSaveStatus = saved
            ? "已切换到标准生产实例（19395 / 8787 / 19391 / 19394，data），客户端已重建。"
            : $"已切换到标准生产实例，但配置写入磁盘失败（{_config.LastSaveError}）。";
        await RefreshBiliConfigAsync();
    }

    [RelayCommand]
    public async Task SaveConnectionProfileAsync()
    {
        Enum.TryParse<EnvironmentPreset>(SelectedPreset, out var preset);
        var next = new ConsoleProfile
        {
            Preset = preset,
            ControlPort = ControlPort,
            OfficePort = OfficePort,
            MemoryPort = MemoryPort,
            BiliPort = BiliPort,
            DouyinPort = DouyinPort,
            RepoRoot = RepoRoot.Trim(),
            DataRoot = DataRoot.Trim(),
            NodeExecutable = string.IsNullOrWhiteSpace(NodeExecutable) ? "node" : NodeExecutable.Trim(),
            OfficeUiToken = OfficeUiToken.Trim(),
            UseDarkTheme = UseDarkTheme,
            UseMockFallbackWhenOffline = UseMockFallbackWhenOffline
        };
        var saved = _config.TryUpdateProfile(next, out var saveError);

        var health = await _control.ProbeHealthAsync();
        if (!saved)
        {
            ConnectionSaveStatus = $"配置仅在内存中生效，写入磁盘失败：{saveError}";
        }
        else
        {
            ConnectionSaveStatus = health is not null
                ? $"配置已保存并重建 HTTP 客户端。探测控制面成功（instanceId={health.InstanceId}）。"
                : "配置已保存并重建 HTTP 客户端（当前控制面未响应，可去概览页启动）。";
        }
        await RefreshBiliConfigAsync();
    }

    [RelayCommand]
    public async Task RefreshBiliConfigAsync()
    {
        IsBiliConfigLoading = true;
        try
        {
            var res = await _bili.GetConfigAsync();
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                BiliSwitches = [];
                BiliConfigStatus = $"无法读取 B 站开关（{_config.Current.BiliBaseUrl}）：{res.Error ?? res.Data?.Error ?? "服务未响应"}";
                return;
            }

            var cfg = res.Data.Config ?? new Dictionary<string, JsonElement>();
            var meta = res.Data.Switches ?? new Dictionary<string, BiliSwitchMeta>();
            var list = new ObservableCollection<BiliSwitchRow>();

            foreach (var (key, info) in meta)
            {
                var enabled = cfg.TryGetValue(key, out var elem) && elem.ValueKind == JsonValueKind.True;
                list.Add(new BiliSwitchRow
                {
                    Key = key,
                    Label = string.IsNullOrWhiteSpace(info.Label) ? key : info.Label,
                    What = info.What ?? string.Empty,
                    IsEnabled = enabled
                });
            }

            BiliSwitches = list;
            var updatedAt = cfg.TryGetValue("updatedAt", out var ua) && ua.ValueKind == JsonValueKind.String
                ? ua.GetString()
                : null;
            BiliConfigStatus = string.IsNullOrWhiteSpace(updatedAt)
                ? $"已同步 {list.Count} 项 B 站开关（{_config.Current.BiliBaseUrl}）。"
                : $"已同步 {list.Count} 项开关 · 上次修改：{updatedAt}";
        }
        finally
        {
            IsBiliConfigLoading = false;
        }
    }

    [RelayCommand]
    public async Task ToggleBiliSwitchAsync(BiliSwitchRow? row)
    {
        if (row is null) return;
        var targetValue = row.IsEnabled;
        var patch = new Dictionary<string, bool> { [row.Key] = targetValue };
        var res = await _bili.SetConfigAsync(patch);
        if (!res.Ok || res.Data is null || !res.Data.Ok)
        {
            row.IsEnabled = !targetValue;
            BiliConfigStatus = $"修改「{row.Label}」失败：{res.Error ?? res.Data?.Error ?? "请求失败"}";
            return;
        }

        BiliConfigStatus = $"已将「{row.Label}」{(targetValue ? "开启" : "关闭")}。";
    }

    [RelayCommand]
    public async Task RefreshAgentListAsync()
    {
        var res = await _control.GetAgentsAsync();
        if (res.Ok && res.Data is not null && res.Data.Agents.Count > 0)
        {
            var opts = res.Data.Agents.Select(a => a.Id).Distinct(StringComparer.OrdinalIgnoreCase).ToList();
            AgentOptions = new ObservableCollection<string>(opts);
            if (!opts.Contains(SelectedAgentId))
            {
                SelectedAgentId = opts[0];
            }
        }
        LoadAgentClosingConfig();
    }

    private void LoadAgentClosingConfig()
    {
        var cfg = _mock.GetClosingConfig(SelectedAgentId);
        ReminderEnabled = cfg.Enabled;
        ToolCallThreshold = cfg.ToolCallThreshold;
        CooldownMinutes = cfg.CooldownMinutes;
        IncludeHandoffPrompt = cfg.IncludeHandoffPrompt;
        MaintenanceWorkspace = cfg.MaintenanceWorkspace;
        ClosingSaveStatus = string.Empty;
    }

    [RelayCommand]
    public void SaveClosingReminderConfig()
    {
        _mock.SaveClosingConfig(new ClosingReminderConfig
        {
            AgentId = SelectedAgentId,
            Enabled = ReminderEnabled,
            ToolCallThreshold = ToolCallThreshold,
            CooldownMinutes = CooldownMinutes,
            IncludeHandoffPrompt = IncludeHandoffPrompt,
            MaintenanceWorkspace = MaintenanceWorkspace.Trim()
        });
        ClosingSaveStatus = $"已保存「{SelectedAgentId}」的收尾提醒设置（Mock，待 Batch 2 接口接入）。";
    }
}
