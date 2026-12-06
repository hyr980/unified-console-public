using System.Diagnostics;
using System.Text;
using System.Text.Json;
using System.Windows;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

namespace UnifiedConsole.Desktop.ViewModels.Pages;

public partial class BiliViewModel : ObservableObject, IDisposable
{
    private readonly BiliApiClient _bili;
    private readonly ConsoleConfigService _config;

    private int _freshIdx;
    private List<string> _lastShowBvids = [];
    private CancellationTokenSource? _qrPollCts;

    [ObservableProperty]
    private string _statusBadge = "正在检测 B 站服务...";

    [ObservableProperty]
    private bool _isLoggedIn;

    [ObservableProperty]
    private bool _isLoading;

    [ObservableProperty]
    private string _statusMessage = string.Empty;

    [ObservableProperty]
    private string _searchKeyword = string.Empty;

    [ObservableProperty]
    private string _listHeaderTitle = "首页推荐";

    [ObservableProperty]
    private ObservableCollection<BiliVideoCardItem> _videos = [];

    [ObservableProperty]
    private BiliVideoCardItem? _selectedVideo;

    // ── Video Detail Pane ──
    [ObservableProperty]
    private bool _hasDetail;

    [ObservableProperty]
    private string _detailBvid = string.Empty;

    [ObservableProperty]
    private string _detailTitle = string.Empty;

    [ObservableProperty]
    private string _detailMeta = string.Empty;

    [ObservableProperty]
    private string _detailDesc = string.Empty;

    [ObservableProperty]
    private string _detailCoverProxyUrl = string.Empty;

    [ObservableProperty]
    private string _activeDetailTab = "comments";

    [ObservableProperty]
    private string _detailContentText = "点选左侧任意视频查看详情、热评、字幕或弹幕。";

    [ObservableProperty]
    private bool _isDetailLoading;

    // ── QR Login Panel ──
    [ObservableProperty]
    private bool _isQrPanelVisible;

    [ObservableProperty]
    private string _qrLoginUrl = string.Empty;

    [ObservableProperty]
    private string _qrLoginStatus = string.Empty;

    public BiliViewModel(BiliApiClient bili, ConsoleConfigService config)
    {
        _bili = bili;
        _config = config;
    }

    public async Task InitializeAsync()
    {
        await RefreshStatusAsync();
        if (Videos.Count == 0)
        {
            await LoadRecommendAsync();
        }
    }

    [RelayCommand]
    public async Task RefreshStatusAsync()
    {
        var res = await _bili.GetStatusAsync();
        if (!res.Ok || res.Data is null || !res.Data.Ok)
        {
            IsLoggedIn = false;
            StatusBadge = $"离线 ({_config.Current.BiliBaseUrl})";
            return;
        }

        IsLoggedIn = res.Data.Credential?.LoggedIn == true;
        StatusBadge = IsLoggedIn ? "在线 · 已登录" : "在线 · 未登录";
    }

    [RelayCommand]
    public async Task LoadRecommendAsync()
    {
        IsLoading = true;
        ListHeaderTitle = "首页推荐";
        StatusMessage = "正在拉取首页推荐...";
        try
        {
            _freshIdx += 1;
            var res = await _bili.GetRecommendAsync(_freshIdx, _lastShowBvids, count: 12);
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                StatusMessage = $"拉取推荐失败：{res.Error ?? res.Data?.Error ?? "服务未响应"}";
                return;
            }

            ApplyVideoList(res.Data.Videos);
            _lastShowBvids = res.Data.Videos
                .Select(v => v.Bvid)
                .Where(s => !string.IsNullOrWhiteSpace(s))
                .ToList();
            StatusMessage = $"已刷新推荐（第 {_freshIdx} 批，共 {Videos.Count} 条）。";
        }
        finally
        {
            IsLoading = false;
        }
    }

    [RelayCommand]
    public async Task SearchAsync()
    {
        var kw = SearchKeyword.Trim();
        if (string.IsNullOrWhiteSpace(kw))
        {
            await LoadRecommendAsync();
            return;
        }

        IsLoading = true;
        ListHeaderTitle = $"搜索：{kw}";
        StatusMessage = $"正在搜索「{kw}」...";
        try
        {
            var res = await _bili.SearchAsync(kw, page: 1, limit: 15);
            if (!res.Ok || res.Data is null || !res.Data.Ok)
            {
                StatusMessage = $"搜索失败：{res.Error ?? res.Data?.Error ?? "服务未响应"}";
                return;
            }

            ApplyVideoList(res.Data.Videos);
            StatusMessage = $"搜索「{kw}」返回 {Videos.Count} 条结果。";
        }
        finally
        {
            IsLoading = false;
        }
    }

    private void ApplyVideoList(IEnumerable<BiliVideoCardItem> items)
    {
        var list = new ObservableCollection<BiliVideoCardItem>();
        foreach (var v in items)
        {
            if (string.IsNullOrWhiteSpace(v.Bvid)) continue;
            v.CoverProxyUrl = _bili.BuildImageProxyUrl(v.Cover);
            list.Add(v);
        }
        Videos = list;
    }

    partial void OnSelectedVideoChanged(BiliVideoCardItem? value)
    {
        if (value is null || string.IsNullOrWhiteSpace(value.Bvid)) return;
        _ = LoadVideoDetailAsync(value.Bvid);
    }

    private async Task LoadVideoDetailAsync(string bvid)
    {
        IsDetailLoading = true;
        HasDetail = true;
        DetailBvid = bvid;
        DetailTitle = SelectedVideo?.Title ?? bvid;
        DetailCoverProxyUrl = SelectedVideo?.CoverProxyUrl ?? string.Empty;
        DetailMeta = SelectedVideo?.MetaLine ?? string.Empty;
        DetailDesc = "正在加载视频详情...";
        DetailContentText = "加载中...";

        try
        {
            var res = await _bili.GetVideoAsync(bvid);
            if (res.Ok && res.Data is not null && res.Data.Ok)
            {
                var d = res.Data;
                DetailTitle = d.Title;
                DetailCoverProxyUrl = _bili.BuildImageProxyUrl(d.Cover);
                DetailDesc = string.IsNullOrWhiteSpace(d.Desc) ? "（无简介）" : d.Desc.Trim();
                var stat = d.Stat;
                DetailMeta = stat is not null
                    ? $"UP: {d.Owner?.Name}  ·  播放 {FormatCount(stat.View)}  ·  点赞 {FormatCount(stat.Like)}  ·  投币 {FormatCount(stat.Coin)}  ·  收藏 {FormatCount(stat.Favorite)}"
                    : $"UP: {d.Owner?.Name}";
            }
            else
            {
                DetailDesc = $"获取详情失败：{res.Error ?? res.Data?.Error ?? "未知错误"}";
            }

            await SwitchDetailTabAsync(ActiveDetailTab);
        }
        finally
        {
            IsDetailLoading = false;
        }
    }

    [RelayCommand]
    public async Task SwitchDetailTabAsync(string? tab)
    {
        if (string.IsNullOrWhiteSpace(tab)) return;
        ActiveDetailTab = tab;
        if (string.IsNullOrWhiteSpace(DetailBvid)) return;

        IsDetailLoading = true;
        DetailContentText = "加载中...";
        try
        {
            if (tab == "subtitle")
            {
                var res = await _bili.GetSubtitleAsync(DetailBvid);
                if (!res.Ok || res.Data is null || !res.Data.Ok)
                {
                    DetailContentText = $"暂无字幕或获取失败：{res.Error ?? res.Data?.Error ?? "无字幕"}";
                    return;
                }
                DetailContentText = string.IsNullOrWhiteSpace(res.Data.Text)
                    ? "该视频暂无可用字幕。"
                    : $"[{res.Data.LangDoc ?? "字幕"} · 共 {res.Data.Count} 句]\n\n{res.Data.Text}";
            }
            else if (tab == "comments")
            {
                var res = await _bili.GetCommentsAsync(DetailBvid, limit: 15);
                if (!res.Ok || res.Data is null || !res.Data.Ok)
                {
                    DetailContentText = $"获取热评失败：{res.Error ?? res.Data?.Error ?? "失败"}";
                    return;
                }
                if (res.Data.Comments.Count == 0)
                {
                    DetailContentText = "暂无热评。";
                    return;
                }
                var sb = new StringBuilder();
                foreach (var c in res.Data.Comments)
                {
                    sb.AppendLine($"【{c.User}】  👍 {c.Like}  💬 {c.ReplyCount}");
                    sb.AppendLine(c.Text);
                    sb.AppendLine();
                }
                DetailContentText = sb.ToString().TrimEnd();
            }
            else if (tab == "danmaku")
            {
                var res = await _bili.GetDanmakuAsync(DetailBvid, limit: 80);
                if (!res.Ok || res.Data is null || !res.Data.Ok)
                {
                    DetailContentText = $"获取弹幕失败：{res.Error ?? res.Data?.Error ?? "失败"}";
                    return;
                }
                if (!string.IsNullOrWhiteSpace(res.Data.Text))
                {
                    DetailContentText = res.Data.Text;
                }
                else if (res.Data.Items is { Count: > 0 })
                {
                    var lines = res.Data.Items.Select(el =>
                        el.ValueKind == JsonValueKind.String
                            ? el.GetString()
                            : (el.TryGetProperty("text", out var tp) ? tp.GetString() : el.ToString()));
                    DetailContentText = string.Join("\n", lines.Where(s => !string.IsNullOrWhiteSpace(s)));
                }
                else
                {
                    DetailContentText = "暂无弹幕。";
                }
            }
        }
        finally
        {
            IsDetailLoading = false;
        }
    }

    [RelayCommand]
    public void OpenCurrentVideoInBrowser()
    {
        if (string.IsNullOrWhiteSpace(DetailBvid)) return;
        try
        {
            Process.Start(new ProcessStartInfo($"https://www.bilibili.com/video/{DetailBvid}") { UseShellExecute = true });
        }
        catch { }
    }

    [RelayCommand]
    public async Task StartQrLoginAsync()
    {
        CancelQrLogin();
        IsQrPanelVisible = true;
        QrLoginUrl = string.Empty;
        QrLoginStatus = "正在向 B 站申请登录二维码...";

        var res = await _bili.GenerateQrAsync();
        if (!res.Ok || res.Data is null || !res.Data.Ok || string.IsNullOrWhiteSpace(res.Data.QrcodeKey))
        {
            QrLoginStatus = $"申请二维码失败：{res.Error ?? res.Data?.Error ?? "未知错误"}";
            return;
        }

        QrLoginUrl = res.Data.Url;
        QrLoginStatus = res.Data.Hint + "（正在每 2.5 秒轮询扫码结果...）";
        var key = res.Data.QrcodeKey;
        _qrPollCts = new CancellationTokenSource();
        _ = PollQrLoopAsync(key, _qrPollCts.Token);
    }

    private async Task PollQrLoopAsync(string qrcodeKey, CancellationToken ct)
    {
        try
        {
            for (var i = 0; i < 80 && !ct.IsCancellationRequested; i++)
            {
                await Task.Delay(2500, ct);
                var poll = await _bili.PollQrAsync(qrcodeKey, ct);
                if (!poll.Ok || poll.Data is null)
                {
                    QrLoginStatus = $"轮询异常：{poll.Error}";
                    continue;
                }

                var st = poll.Data.Status;
                if (st == "ok" || st == "success" || !string.IsNullOrWhiteSpace(poll.Data.SavedAt))
                {
                    QrLoginStatus = $"登录成功！凭据已保存（{poll.Data.SavedAt}）。";
                    await RefreshStatusAsync();
                    return;
                }
                if (st == "expired")
                {
                    QrLoginStatus = "二维码已失效，请重新点击「扫码登录」。";
                    return;
                }
                if (st == "scanned")
                {
                    QrLoginStatus = "已扫码，请在 B 站 App 上点击确认（建议勾选长期登录）...";
                }
            }
        }
        catch (OperationCanceledException) { }
    }

    [RelayCommand]
    public void CopyQrUrl()
    {
        if (string.IsNullOrWhiteSpace(QrLoginUrl)) return;
        try
        {
            Clipboard.SetText(QrLoginUrl);
            QrLoginStatus = "已复制登录链接到剪贴板，可用浏览器打开或生成二维码扫描。";
        }
        catch { }
    }

    [RelayCommand]
    public void CancelQrLogin()
    {
        _qrPollCts?.Cancel();
        _qrPollCts?.Dispose();
        _qrPollCts = null;
        IsQrPanelVisible = false;
    }

    private static string FormatCount(long n) => n >= 10000 ? $"{n / 10000.0:F1}万" : n.ToString();

    public void Dispose()
    {
        _qrPollCts?.Cancel();
        _qrPollCts?.Dispose();
    }
}
