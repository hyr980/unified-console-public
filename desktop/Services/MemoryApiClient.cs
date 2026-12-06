using System.Text;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

public sealed class MemoryApiClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly ConsoleConfigService _config;
    private HttpClient _http;

    public MemoryApiClient(ConsoleConfigService config)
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
        BaseAddress = new Uri(profile.MemoryBaseUrl),
        Timeout = TimeSpan.FromSeconds(15)
    };

    public async Task<bool> CheckHealthAsync(CancellationToken ct = default)
    {
        try
        {
            using var resp = await _http.GetAsync("/health", ct);
            return resp.IsSuccessStatusCode;
        }
        catch
        {
            return false;
        }
    }

    public Task<ApiCallResult<MemoryRecallResponse>> RecallAsync(
        string query,
        int topK = 12,
        string domain = "memory",
        CancellationToken ct = default)
    {
        var path = $"/recall?q={Uri.EscapeDataString(query)}&topK={topK}&domain={Uri.EscapeDataString(domain)}";
        return GetAsync<MemoryRecallResponse>(path, ct);
    }

    public Task<ApiCallResult<MemoryDetail>> GetDetailAsync(long id, CancellationToken ct = default)
        => GetAsync<MemoryDetail>($"/get?id={id}", ct);

    public Task<ApiCallResult<MaintenanceTasksResponse>> ListMaintenanceTasksAsync(CancellationToken ct = default)
        => GetAsync<MaintenanceTasksResponse>("/tasks?limit=100", ct);

    public Task<ApiCallResult<MemoryCategoriesResponse>> ListCategoriesAsync(
        string domain = "memory",
        CancellationToken ct = default)
        => GetAsync<MemoryCategoriesResponse>($"/list?categories=1&domain={Uri.EscapeDataString(domain)}", ct);

    public Task<ApiCallResult<MemoryCategoryItemsResponse>> ListCategoryItemsAsync(
        string category,
        int limit = 50,
        string domain = "memory",
        CancellationToken ct = default)
    {
        var path = $"/list?category={Uri.EscapeDataString(category)}&limit={limit}&domain={Uri.EscapeDataString(domain)}";
        return GetAsync<MemoryCategoryItemsResponse>(path, ct);
    }

    public Task<ApiCallResult<MemoryCatalogResponse>> PreviewCatalogAsync(bool full = true, CancellationToken ct = default)
    {
        var path = full ? "/catalog?full=1" : "/catalog";
        return PostAsync<MemoryCatalogResponse>(path, new { write = false }, null, ct);
    }

    public Task<ApiCallResult<AgentBucketListResponse>> GetAgentBucketListAsync(string agentId, CancellationToken ct = default)
        => GetAsync<AgentBucketListResponse>("/bucket/agent/list", new Dictionary<string, string> { ["x-mem3-agent"] = agentId }, ct);

    public Task<ApiCallResult<AgentBucketStatsResponse>> GetAgentBucketStatsAsync(string agentId, CancellationToken ct = default)
        => GetAsync<AgentBucketStatsResponse>("/bucket/agent/stats", new Dictionary<string, string> { ["x-mem3-agent"] = agentId }, ct);

    public Task<ApiCallResult<AgentBucketInjectResponse>> GetAgentBucketInjectAsync(string agentId, CancellationToken ct = default)
        => GetAsync<AgentBucketInjectResponse>("/bucket/agent/inject", new Dictionary<string, string> { ["x-mem3-agent"] = agentId }, ct);

    public Task<ApiCallResult<AgentBucketVersionsResponse>> GetAgentBucketVersionsAsync(string agentId, long id)
        => GetAsync<AgentBucketVersionsResponse>(
            $"/bucket/agent/versions?id={id}", new Dictionary<string, string> { ["x-mem3-agent"] = agentId }, default);

    // ── 情绪 v2（2026-11-19 接真接口，原来是 Mock）──
    //
    // ⚠️ 身份规矩跟后端 `resolveEmotionAgent` 同一条（别在客户端另发明一套）：
    //    · 读**自己**的情绪 ⇒ 带 `x-mem3-agent: <自己>`，不要 `?agent=`
    //    · 读**别人**的情绪 ⇒ 必须 `?agent=<id>` ＋ `x-console-internal: <凭条>`
    //      光带 `x-mem3-agent` 去读别人，后端给你的还是你自己的 —— 那不叫"看到了别人的"。
    //    桌面端是管理员视角，所以走第二条：从 `<数据根>/control/internal.token` 读凭条。

    /// <summary>哪些 agent 有情绪记录（下拉框与空状态判据）。不需要凭条。</summary>
    public Task<ApiCallResult<EmotionAgentsResponse>> GetEmotionAgentsAsync(CancellationToken ct = default)
        => GetAsync<EmotionAgentsResponse>("/emotion2/agents", ct);

    /// <summary>
    /// 读某个 agent 的情绪状态。**管理员视角**（`?agent=` ＋ 内部凭条）。
    /// 凭条读不到时回 `Ok=false` 并说明原因 —— 不静默退回 Mock。
    /// </summary>
    public async Task<ApiCallResult<EmotionStateResponse>> GetEmotionStateAsync(
        string agentId,
        int maxItems = 3,
        string dataRoot = "",
        CancellationToken ct = default)
    {
        var path = $"/emotion2/state?agent={Uri.EscapeDataString(agentId)}&maxItems={maxItems}";
        var headers = new Dictionary<string, string>();
        var token = await TryReadInternalTokenAsync(dataRoot, ct);
        if (token is null)
        {
            // ⚠️ 不拿空凭条硬打：那样后端回 403，错误信息只会说「需要内部凭条」，
            //    看不出是"文件没找到"还是"凭条不对"。这里直接说人话。
            return new ApiCallResult<EmotionStateResponse>
            {
                Ok = false,
                Error = $"读不到控制台内部凭条（{Path.Combine(dataRoot, "control", "internal.token")}）—— 看别人的情绪需要它。"
            };
        }
        headers["x-console-internal"] = token;
        return await GetAsync<EmotionStateResponse>(path, headers, ct);
    }

    /// <summary>读内部凭条；读不到/为空回 null（调用方要如实报错，别静默降级）。</summary>
    private static async Task<string?> TryReadInternalTokenAsync(string dataRoot, CancellationToken ct)
    {
        if (string.IsNullOrWhiteSpace(dataRoot)) return null;
        try
        {
            var file = Path.Combine(dataRoot, "control", "internal.token");
            if (!File.Exists(file)) return null;
            var token = (await File.ReadAllTextAsync(file, ct)).Trim();
            return token.Length == 0 ? null : token;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return null;
        }
    }

    public async Task<ApiCallResult<JsonElement>> RestoreAgentBucketVersionAsync(string agentId, long id, int version, string dataRoot)
    {
        string token;
        try
        {
            token = (await File.ReadAllTextAsync(Path.Combine(dataRoot, "control", "internal.token"))).Trim();
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            return new ApiCallResult<JsonElement> { Ok = false, Error = "无法读取控制台管理凭条。" };
        }
        if (token.Length == 0)
            return new ApiCallResult<JsonElement> { Ok = false, Error = "控制台管理凭条为空。" };

        return await PostAsync<JsonElement>(
            $"/bucket/agent/restore?agentId={Uri.EscapeDataString(agentId)}", new { id, version },
            new Dictionary<string, string> { ["x-console-internal"] = token }, default);
    }

    public async Task<ApiCallResult<JsonElement>> OpenAccountPermanentLayerAsync(
        string agentId,
        string dataRoot,
        CancellationToken ct = default)
    {
        var tokenFile = Path.Combine(dataRoot, "control", "internal.token");
        if (!File.Exists(tokenFile))
        {
            return new ApiCallResult<JsonElement>
            {
                Ok = false,
                Error = $"找不到内部凭条：{tokenFile}"
            };
        }

        var token = (await File.ReadAllTextAsync(tokenFile, ct)).Trim();
        var headers = new Dictionary<string, string> { ["x-console-internal"] = token };
        return await PostAsync<JsonElement>($"/account/open?agent={Uri.EscapeDataString(agentId)}", new { }, headers, ct);
    }

    private Task<ApiCallResult<T>> GetAsync<T>(string path, CancellationToken ct)
        => GetAsync<T>(path, null, ct);

    private async Task<ApiCallResult<T>> GetAsync<T>(string path, Dictionary<string, string>? headers, CancellationToken ct)
    {
        try
        {
            using var req = new HttpRequestMessage(HttpMethod.Get, path);
            if (headers is not null)
            {
                foreach (var kv in headers)
                {
                    req.Headers.TryAddWithoutValidation(kv.Key, kv.Value);
                }
            }
            using var resp = await _http.SendAsync(req, ct);
            var raw = await resp.Content.ReadAsStringAsync(ct);
            if (!resp.IsSuccessStatusCode)
            {
                return new ApiCallResult<T>
                {
                    Ok = false,
                    StatusCode = (int)resp.StatusCode,
                    Error = ExtractError(raw, resp.ReasonPhrase)
                };
            }

            var data = JsonSerializer.Deserialize<T>(raw, JsonOpts);
            return new ApiCallResult<T> { Ok = true, StatusCode = (int)resp.StatusCode, Data = data };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, Error = ex.Message };
        }
    }

    private async Task<ApiCallResult<T>> PostAsync<T>(
        string path,
        object body,
        Dictionary<string, string>? headers,
        CancellationToken ct)
    {
        try
        {
            using var req = new HttpRequestMessage(HttpMethod.Post, path)
            {
                Content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json")
            };
            if (headers is not null)
            {
                foreach (var kv in headers)
                {
                    req.Headers.TryAddWithoutValidation(kv.Key, kv.Value);
                }
            }

            using var resp = await _http.SendAsync(req, ct);
            var raw = await resp.Content.ReadAsStringAsync(ct);
            if (!resp.IsSuccessStatusCode)
            {
                return new ApiCallResult<T>
                {
                    Ok = false,
                    StatusCode = (int)resp.StatusCode,
                    Error = ExtractError(raw, resp.ReasonPhrase)
                };
            }

            var data = JsonSerializer.Deserialize<T>(raw, JsonOpts);
            return new ApiCallResult<T> { Ok = true, StatusCode = (int)resp.StatusCode, Data = data };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, Error = ex.Message };
        }
    }

    private static string ExtractError(string raw, string? fallback)
    {
        if (!string.IsNullOrWhiteSpace(raw))
        {
            try
            {
                using var doc = JsonDocument.Parse(raw);
                if (doc.RootElement.TryGetProperty("error", out var errProp) && errProp.ValueKind == JsonValueKind.String)
                {
                    return errProp.GetString() ?? raw;
                }
            }
            catch
            {
                // Ignore
            }
            return raw;
        }
        return fallback ?? "请求失败";
    }

    public void Dispose()
    {
        _config.ProfileChanged -= OnProfileChanged;
        _http.Dispose();
    }
}
