using System.Net.Http.Json;
using System.Text;
using System.Text.Json;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

public sealed class BiliApiClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly ConsoleConfigService _config;
    private HttpClient _http;

    public BiliApiClient(ConsoleConfigService config)
    {
        _config = config;
        _http = BuildClient(config.Current);
        _config.ProfileChanged += OnProfileChanged;
    }

    private void OnProfileChanged(ConsoleProfile profile)
    {
        var old = Interlocked.Exchange(ref _http, BuildClient(profile));
        old.Dispose();
    }

    private static HttpClient BuildClient(ConsoleProfile profile) => new(new HttpClientHandler { UseProxy = false })
    {
        BaseAddress = new Uri(profile.BiliBaseUrl),
        Timeout = TimeSpan.FromSeconds(20)
    };

    public string BuildImageProxyUrl(string? rawCoverUrl)
    {
        if (string.IsNullOrWhiteSpace(rawCoverUrl)) return string.Empty;
        var normalized = rawCoverUrl.StartsWith("//", StringComparison.Ordinal)
            ? $"https:{rawCoverUrl}"
            : rawCoverUrl;
        return $"{_config.Current.BiliBaseUrl}/api/image?url={Uri.EscapeDataString(normalized)}";
    }

    public Task<ApiCallResult<BiliStatusResponse>> GetStatusAsync(CancellationToken ct = default)
        => GetAsync<BiliStatusResponse>("/api/status", ct);

    public Task<ApiCallResult<BiliConfigResponse>> GetConfigAsync(CancellationToken ct = default)
        => GetAsync<BiliConfigResponse>("/api/config", ct);

    public Task<ApiCallResult<BiliConfigResponse>> SetConfigAsync(Dictionary<string, bool> patch, CancellationToken ct = default)
        => PostAsync<BiliConfigResponse>("/api/config", patch, ct);

    public Task<ApiCallResult<BiliRecommendResponse>> GetRecommendAsync(
        int freshIdx,
        IEnumerable<string>? lastShowBvids = null,
        int count = 12,
        CancellationToken ct = default)
        => PostAsync<BiliRecommendResponse>("/api/recommend", new
        {
            freshIdx,
            count,
            lastShowBvids = lastShowBvids?.Where(s => !string.IsNullOrWhiteSpace(s)).ToArray() ?? []
        }, ct);

    public Task<ApiCallResult<BiliSearchResponse>> SearchAsync(
        string keyword,
        int page = 1,
        int limit = 15,
        CancellationToken ct = default)
        => PostAsync<BiliSearchResponse>("/api/search", new { keyword, page, limit }, ct);

    public Task<ApiCallResult<BiliVideoDetailResponse>> GetVideoAsync(string bvid, CancellationToken ct = default)
        => PostAsync<BiliVideoDetailResponse>("/api/video", new { bvid }, ct);

    public Task<ApiCallResult<BiliSubtitleResponse>> GetSubtitleAsync(string bvid, CancellationToken ct = default)
        => PostAsync<BiliSubtitleResponse>("/api/subtitle", new { bvid }, ct);

    public Task<ApiCallResult<BiliCommentsResponse>> GetCommentsAsync(string bvid, int limit = 15, CancellationToken ct = default)
        => PostAsync<BiliCommentsResponse>("/api/comments", new { bvid, limit }, ct);

    public Task<ApiCallResult<BiliDanmakuResponse>> GetDanmakuAsync(string bvid, int limit = 80, CancellationToken ct = default)
        => PostAsync<BiliDanmakuResponse>("/api/danmaku", new { bvid, limit }, ct);

    public Task<ApiCallResult<BiliQrResponse>> GenerateQrAsync(CancellationToken ct = default)
        => PostAsync<BiliQrResponse>("/api/login/qr", new { }, ct);

    public Task<ApiCallResult<BiliQrPollResponse>> PollQrAsync(string qrcodeKey, CancellationToken ct = default)
        => PostAsync<BiliQrPollResponse>("/api/login/poll", new { qrcodeKey }, ct);

    private async Task<ApiCallResult<T>> GetAsync<T>(string path, CancellationToken ct)
    {
        try
        {
            using var resp = await _http.GetAsync(path, ct);
            return await ParseAsync<T>(resp, ct);
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, StatusCode = 0, Error = ex.Message };
        }
    }

    private async Task<ApiCallResult<T>> PostAsync<T>(string path, object body, CancellationToken ct)
    {
        try
        {
            var json = JsonSerializer.Serialize(body, JsonOpts);
            using var content = new StringContent(json, Encoding.UTF8, "application/json");
            using var resp = await _http.PostAsync(path, content, ct);
            return await ParseAsync<T>(resp, ct);
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, StatusCode = 0, Error = ex.Message };
        }
    }

    private static async Task<ApiCallResult<T>> ParseAsync<T>(HttpResponseMessage resp, CancellationToken ct)
    {
        var raw = await resp.Content.ReadAsStringAsync(ct);
        try
        {
            var data = JsonSerializer.Deserialize<T>(raw, JsonOpts);
            if (resp.IsSuccessStatusCode)
            {
                return new ApiCallResult<T> { Ok = true, StatusCode = (int)resp.StatusCode, Data = data };
            }

            string? err = null;
            try
            {
                using var doc = JsonDocument.Parse(raw);
                if (doc.RootElement.TryGetProperty("error", out var ep))
                {
                    err = ep.GetString();
                }
            }
            catch { }

            return new ApiCallResult<T>
            {
                Ok = false,
                StatusCode = (int)resp.StatusCode,
                Data = data,
                Error = string.IsNullOrWhiteSpace(err) ? $"HTTP {(int)resp.StatusCode}" : err
            };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T>
            {
                Ok = false,
                StatusCode = (int)resp.StatusCode,
                Error = $"解析响应失败：{ex.Message}"
            };
        }
    }

    public void Dispose()
    {
        _config.ProfileChanged -= OnProfileChanged;
        _http.Dispose();
    }
}
