using System.IO;
using System.Text.Json;
using System.Windows.Media.Imaging;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public partial class DouyinViewModel : ObservableObject
{
    private readonly DouyinApiClient _douyin;
    private readonly ConsoleConfigService _config;
    private bool _suppressSwitchSave;

    [ObservableProperty]
    private string _statusBadge = "正在检测抖音服务...";

    [ObservableProperty]
    private string _statusMessage = string.Empty;

    [ObservableProperty]
    private bool _isBusy;

    [ObservableProperty]
    private bool _isLoggedIn;

    [ObservableProperty]
    private string _cliInfoText = "尚未检测";

    [ObservableProperty]
    private string _authDetailText = "点击「检查登录态」可查询本机授权状态（单次 CLI 启动约需 15 秒）。";

    [ObservableProperty]
    private ObservableCollection<DouyinSwitchItem> _switches = [];

    // ── QR Login Panel ──
    [ObservableProperty]
    private bool _isQrPanelVisible;

    [ObservableProperty]
    private BitmapImage? _qrImage;

    [ObservableProperty]
    private string _qrStatusText = string.Empty;

    [ObservableProperty]
    private string _qrExpiresText = string.Empty;

    // ── Quick Query Panel ──
    [ObservableProperty]
    private string _searchKeyword = string.Empty;

    [ObservableProperty]
    private string _resultHeader = "查询结果";

    [ObservableProperty]
    private string _resultText = "登录完成后，可在此直接测试搜索视频、查看自己的作品列表或账号资料。";

    public DouyinViewModel(DouyinApiClient douyin, ConsoleConfigService config)
    {
        _douyin = douyin;
        _config = config;
    }

    public async Task InitializeAsync()
    {
        await RefreshOverviewAsync();
    }

    [RelayCommand]
    public async Task RefreshOverviewAsync()
    {
        IsBusy = true;
        StatusMessage = "正在刷新抖音后端状态...";
        try
        {
            var st = await _douyin.GetStatusAsync(checkAuth: false);
            if (!st.Ok || st.Data is null || !st.Data.Ok)
            {
                IsLoggedIn = false;
                StatusBadge = $"离线 ({_config.Current.DouyinBaseUrl})";
                CliInfoText = "后端未连接";
                StatusMessage = $"无法连接抖音后端：{st.Error ?? st.Data?.Error ?? "服务未启动"}";
                return;
            }

            var cli = st.Data.Cli;
            var ver = string.IsNullOrWhiteSpace(cli?.Version) ? "版本预热中" : $"v{cli.Version}";
            CliInfoText = cli?.Installed == true
                ? $"已安装（{ver}）\n{cli.Path}"
                : "未找到 douyin-open-cli.exe";

            StatusBadge = cli?.Installed == true
                ? (IsLoggedIn ? $"在线 · {ver} · 已登录" : $"在线 · {ver}")
                : "在线 · 缺少 CLI";

            var cfg = await _douyin.GetConfigAsync();
            if (cfg.Ok && cfg.Data?.Ok == true)
            {
                ApplySwitches(cfg.Data.Config, cfg.Data.Switches);
            }

            StatusMessage = "状态与功能开关已刷新。";
        }
        finally
        {
            IsBusy = false;
        }
    }

    private void ApplySwitches(Dictionary<string, JsonElement>? values, Dictionary<string, DouyinSwitchMeta>? meta)
    {
        _suppressSwitchSave = true;
        try
        {
            Switches.Clear();
            if (meta is null) return;
            foreach (var (key, info) in meta)
            {
                var enabled = false;
                if (values is not null && values.TryGetValue(key, out var val) && val.ValueKind == JsonValueKind.True)
                {
                    enabled = true;
                }
                Switches.Add(new DouyinSwitchItem
                {
                    Key = key,
                    Label = info.Label,
                    Description = info.What,
                    IsEnabled = enabled
                });
            }
        }
        finally
        {
            _suppressSwitchSave = false;
        }
    }

    public async Task ToggleSwitchAsync(DouyinSwitchItem item)
    {
        if (_suppressSwitchSave) return;
        StatusMessage = $"正在保存「{item.Label}」开关...";
        var res = await _douyin.SetConfigAsync(new Dictionary<string, bool> { [item.Key] = item.IsEnabled });
        if (!res.Ok || res.Data?.Ok != true)
        {
            StatusMessage = $"保存失败：{res.Error ?? res.Data?.Error ?? "未知错误"}";
            await RefreshOverviewAsync();
            return;
        }
        StatusMessage = $"已更新「{item.Label}」→ {(item.IsEnabled ? "开启" : "关闭")}。";
    }

    [RelayCommand]
    public async Task CheckAuthStatusAsync()
    {
        IsBusy = true;
        StatusMessage = "正在查询抖音登录态（约需 15 秒）...";
        try
        {
            var res = await _douyin.AuthStatusAsync();
            if (!res.Ok || res.Data is null)
            {
                StatusMessage = $"查询失败：{res.Error ?? "请求失败"}";
                return;
            }
            if (!res.Data.Ok)
            {
                StatusMessage = $"查询返回异常：{res.Data.GetErrorText() ?? "未知错误"}";
                ResultHeader = "登录状态原始返回";
                ResultText = FormatJson(res.Data.Data);
                return;
            }

            var data = res.Data.Data;
            var loggedIn = TryGetBool(data, "logged_in");
            var expiresAt = TryGetString(data, "expires_at");
            var reason = TryGetString(data, "reauthorization_reason");

            IsLoggedIn = loggedIn;
            StatusBadge = loggedIn ? "在线 · 已登录" : "在线 · 未登录";
            AuthDetailText = loggedIn
                ? $"已登录（个人号授权有效）\n到期时间：{(string.IsNullOrWhiteSpace(expiresAt) ? "以接口返回为准（通常 24h）" : expiresAt)}"
                : $"当前未登录（原因：{(string.IsNullOrWhiteSpace(reason) ? "无本地凭据" : reason)}）";

            StatusMessage = loggedIn ? "登录态有效。" : "当前未登录，可点击「扫码登录」。";
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task BeginQrLoginAsync()
    {
        IsBusy = true;
        IsQrPanelVisible = true;
        QrImage = null;
        QrStatusText = "正在向抖音开放平台申请登录二维码（约需 15 秒）...";
        QrExpiresText = string.Empty;
        StatusMessage = "正在获取扫码二维码...";
        try
        {
            var res = await _douyin.BeginLoginAsync(force: false);
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                QrStatusText = $"获取二维码失败：{res.Error ?? res.Data?.GetErrorText() ?? "未知错误"}";
                StatusMessage = QrStatusText;
                return;
            }

            var status = TryGetString(res.Data.Data, "status");
            if (string.Equals(status, "success", StringComparison.OrdinalIgnoreCase))
            {
                IsLoggedIn = true;
                IsQrPanelVisible = false;
                StatusBadge = "在线 · 已登录";
                AuthDetailText = "已复用本机有效登录态，无需重新扫码。";
                StatusMessage = "已有有效登录态，已直接复用。";
                return;
            }

            var expires = TryGetString(res.Data.Data, "expires_at");
            QrExpiresText = string.IsNullOrWhiteSpace(expires) ? string.Empty : $"二维码有效期至：{expires}";

            var bytes = await _douyin.GetQrImageBytesAsync();
            if (bytes is not null && bytes.Length > 0)
            {
                QrImage = DecodeBitmap(bytes);
                QrStatusText = "请用手机抖音「扫一扫」扫描左侧二维码并确认授权，完成后点击「我已扫码，确认登录」。";
            }
            else
            {
                var qrPath = TryGetString(res.Data.Data, "qr_image_path");
                QrStatusText = $"二维码已生成但未能加载预览，本地路径：{qrPath}";
            }
            StatusMessage = "二维码已就绪，等待扫码确认。";
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task CompleteQrLoginAsync()
    {
        IsBusy = true;
        QrStatusText = "正在核对扫码授权结果（约需 15 秒）...";
        StatusMessage = "正在核对授权结果...";
        try
        {
            var res = await _douyin.CompleteLoginAsync();
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                QrStatusText = $"核对失败：{res.Error ?? res.Data?.GetErrorText() ?? "未知错误"}";
                StatusMessage = QrStatusText;
                return;
            }

            var status = TryGetString(res.Data.Data, "status");
            if (string.Equals(status, "pending", StringComparison.OrdinalIgnoreCase))
            {
                QrStatusText = "尚未确认授权（pending），请在手机抖音点击确认后再点一次「我已扫码，确认登录」。";
                StatusMessage = "等待手机端确认...";
                return;
            }

            IsLoggedIn = true;
            IsQrPanelVisible = false;
            QrImage = null;
            StatusBadge = "在线 · 已登录";
            AuthDetailText = "扫码登录成功！授权通常有效 24 小时。";
            StatusMessage = "抖音登录成功！";
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public void CloseQrPanel()
    {
        IsQrPanelVisible = false;
        QrImage = null;
    }

    [RelayCommand]
    public async Task LogoutAsync()
    {
        IsBusy = true;
        StatusMessage = "正在退出本地抖音登录态...";
        try
        {
            var res = await _douyin.LogoutAsync();
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                StatusMessage = $"退出失败：{res.Error ?? res.Data?.GetErrorText() ?? "未知错误"}";
                return;
            }
            IsLoggedIn = false;
            IsQrPanelVisible = false;
            StatusBadge = "在线 · 未登录";
            AuthDetailText = "已退出当前本地登录态。";
            StatusMessage = "已退出登录。";
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task SearchVideoAsync()
    {
        var kw = SearchKeyword.Trim();
        if (string.IsNullOrWhiteSpace(kw))
        {
            StatusMessage = "请先输入搜索关键词。";
            return;
        }

        IsBusy = true;
        ResultHeader = $"视频搜索：{kw}";
        StatusMessage = $"正在搜索「{kw}」（约需 15 秒）...";
        try
        {
            var res = await _douyin.SearchVideoAsync(kw, count: 10);
            ApplyQueryResult(res);
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task LoadMyVideosAsync()
    {
        IsBusy = true;
        ResultHeader = "我的作品列表";
        StatusMessage = "正在查询作品列表（约需 15 秒）...";
        try
        {
            var res = await _douyin.ListMyVideosAsync(count: 10);
            ApplyQueryResult(res);
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task LoadMyFavoritesAsync()
    {
        IsBusy = true;
        ResultHeader = "我的收藏列表";
        StatusMessage = "正在查询收藏列表...";
        try
        {
            var res = await _douyin.ListMyFavoritesAsync(count: 10);
            ApplyQueryResult(res);
        }
        finally
        {
            IsBusy = false;
        }
    }

    [RelayCommand]
    public async Task LoadUserProfileAsync()
    {
        IsBusy = true;
        ResultHeader = "当前账号资料";
        StatusMessage = "正在查询账号资料（约需 15 秒）...";
        try
        {
            var res = await _douyin.GetUserProfileAsync();
            ApplyQueryResult(res);
        }
        finally
        {
            IsBusy = false;
        }
    }

    private void ApplyQueryResult(ApiCallResult<DouyinGenericResponse> res)
    {
        if (!res.Ok || res.Data is null)
        {
            ResultText = $"请求失败：{res.Error ?? "未知错误"}";
            StatusMessage = ResultText;
            return;
        }
        if (!res.Data.Ok)
        {
            var err = res.Data.GetErrorText() ?? "接口返回失败";
            ResultText = $"接口返回失败：{err}\n\n{FormatJson(res.Data.Data)}";
            StatusMessage = $"查询失败：{err}";
            return;
        }
        ResultText = FormatJson(res.Data.Data);
        StatusMessage = "查询完成。";
    }

    private static BitmapImage DecodeBitmap(byte[] bytes)
    {
        using var ms = new MemoryStream(bytes);
        var bmp = new BitmapImage();
        bmp.BeginInit();
        bmp.CacheOption = BitmapCacheOption.OnLoad;
        bmp.StreamSource = ms;
        bmp.EndInit();
        bmp.Freeze();
        return bmp;
    }

    private static string FormatJson(JsonElement? el)
    {
        if (el is null || el.Value.ValueKind is JsonValueKind.Null or JsonValueKind.Undefined)
        {
            return "(空)";
        }
        return JsonSerializer.Serialize(el.Value, new JsonSerializerOptions
        {
            WriteIndented = true,
            Encoder = System.Text.Encodings.Web.JavaScriptEncoder.UnsafeRelaxedJsonEscaping
        });
    }

    private static bool TryGetBool(JsonElement? el, string prop)
        => el is not null
           && el.Value.ValueKind == JsonValueKind.Object
           && el.Value.TryGetProperty(prop, out var v)
           && v.ValueKind == JsonValueKind.True;

    private static string? TryGetString(JsonElement? el, string prop)
        => el is not null
           && el.Value.ValueKind == JsonValueKind.Object
           && el.Value.TryGetProperty(prop, out var v)
           && v.ValueKind == JsonValueKind.String
            ? v.GetString()
            : null;
}
