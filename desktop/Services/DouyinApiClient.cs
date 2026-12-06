using System.Text;
using System.Text.Json;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

public sealed class DouyinApiClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly ConsoleConfigService _config;
    private HttpClient _http;

    public DouyinApiClient(ConsoleConfigService config)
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

    // douyin-open-cli.exe v1.0.8 启动有 ~15s 内置埋点超时，客户端给足 65s 余量
    private static HttpClient BuildClient(ConsoleProfile profile) => new(new HttpClientHandler { UseProxy = false })
    {
        BaseAddress = new Uri(profile.DouyinBaseUrl),
        Timeout = TimeSpan.FromSeconds(65)
    };

    public Task<ApiCallResult<DouyinStatusResponse>> GetStatusAsync(bool checkAuth = false, CancellationToken ct = default)
        => GetAsync<DouyinStatusResponse>(checkAuth ? "/api/status?checkAuth=1" : "/api/status", ct);

    public Task<ApiCallResult<DouyinConfigResponse>> GetConfigAsync(CancellationToken ct = default)
        => GetAsync<DouyinConfigResponse>("/api/config", ct);

    public Task<ApiCallResult<DouyinConfigResponse>> SetConfigAsync(Dictionary<string, bool> patch, CancellationToken ct = default)
        => PostAsync<DouyinConfigResponse>("/api/config", patch, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> AuthStatusAsync(CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/auth/status", new { }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> BeginLoginAsync(bool force = false, CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/auth/login/begin", new { force }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> CompleteLoginAsync(CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/auth/login/complete", new { }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> LogoutAsync(CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/auth/logout", new { }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> ListMyFavoritesAsync(int count = 10, CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/user/favorites", new { count }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> GetUserProfileAsync(CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/user/profile", new { }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> SearchVideoAsync(string keyword, int count = 10, CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/search/video", new { keyword, count }, ct);

    public Task<ApiCallResult<DouyinGenericResponse>> ListMyVideosAsync(int count = 10, CancellationToken ct = default)
        => PostAsync<DouyinGenericResponse>("/api/video/list", new { count }, ct);

    public async Task<byte[]?> GetQrImageBytesAsync(CancellationToken ct = default)
    {
        try
        {
            using var resp = await _http.GetAsync("/api/qr", ct);
            if (!resp.IsSuccessStatusCode) return null;
            return await resp.Content.ReadAsByteArrayAsync(ct);
        }
        catch
        {
            return null;
        }
    }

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
                    err = ep.ValueKind == JsonValueKind.String ? ep.GetString() : ep.GetRawText();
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
