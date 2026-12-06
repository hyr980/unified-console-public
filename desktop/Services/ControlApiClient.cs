using System.Diagnostics;
using System.Net;
using System.Net.Http.Json;
using System.Text;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

public sealed class ApiCallResult<T>
{
    public bool Ok { get; init; }
    public int StatusCode { get; init; }
    public T? Data { get; init; }
    public string? Error { get; init; }
    public BindingMutationResponse? ConflictBody { get; init; }
}

public sealed class ControlApiClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly ConsoleConfigService _config;
    private HttpClient _http;

    public ControlApiClient(ConsoleConfigService config)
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

    // ⚠️ 2026-12-05 修（缺陷：一个全局 12 秒把 /ensure、/stop、/retry 全掐死）：
    //    原来这里写死 `Timeout = 12 秒`。HttpClient.Timeout 是**这个客户端所有请求的总期限**，
    //    而 CreateLinkedTokenSource 只能让超时更短、压不过它 ⇒ EnsureAsync 里那句
    //    `CancelAfter(45 秒)` 形同虚设，/ensure 12 秒就被掐断；可 supervisor 侧等就绪的
    //    上限是 25 秒（supervisor/index.mjs:468），shared/ensure.mjs 默认 40 秒
    //    ⇒ **必被截断**：界面报「启动失败」时后端其实正在起。
    //    ⇒ 现在客户端本身不设期限，**每个调用各带自己的 CancellationToken 期限**，
    //       下面那张表是唯一正本，别再往 BuildClient 里塞总超时。
    private static HttpClient BuildClient(ConsoleProfile profile) => new(new HttpClientHandler { UseProxy = false })
    {
        BaseAddress = new Uri(profile.ControlBaseUrl),
        // 期限交给每次调用的 CTS，这里必须无限：否则长请求又会像以前那样被 HttpClient 先掐掉。
        Timeout = System.Threading.Timeout.InfiniteTimeSpan
    };

    // ── 各调用自己的期限（唯一正本；改这里就等于改所有调用方的行为）──
    // 依据（读源码核对过，不是估的）：
    //   · 普通读（status/agents/logs/bindings…）：短请求，12 秒够，保持原来的手感；
    //   · /health 探活：本机端口，没监听会立刻被拒，3 秒只兜「端口通但不应答」；
    //   · /ensure：supervisor 等就绪上限 25 秒（index.mjs:468），office/memory 并行
    //              ⇒ 最坏约 26 秒，再算回快照探活 0.8 秒；取 60 秒（2.4 倍余量），
    //              也比 shared/ensure.mjs 的默认 40 秒长；
    //   · /stop：stopServiceQuietly 最坏 5 秒 + 兜底 8 秒 = 13 秒（index.mjs:743、321），取 30 秒；
    //   · /retry：forceRestart 会「先停（默认 15 秒 + 兜底 8 秒）+ 再起（等就绪 25 秒）」≈ 50 秒，取 60 秒。
    private static readonly TimeSpan ReadTimeout = TimeSpan.FromSeconds(12);
    private static readonly TimeSpan HealthTimeout = TimeSpan.FromSeconds(3);
    private static readonly TimeSpan EnsureTimeout = TimeSpan.FromSeconds(60);
    private static readonly TimeSpan StopTimeout = TimeSpan.FromSeconds(30);
    private static readonly TimeSpan RetryTimeout = TimeSpan.FromSeconds(60);

    /// <summary>
    /// 给一次调用套上它自己的期限。
    /// ⚠️ 用 CreateLinkedTokenSource：外部 ct 照样能取消（取消能力没丢），
    ///    只是多了「到点自动断」这一层 —— 这才是原来那个 CancelAfter 想干的事。
    /// 返回的 CTS 由调用方 using 释放。
    /// </summary>
    private static CancellationTokenSource WithDeadline(TimeSpan timeout, CancellationToken ct)
    {
        var cts = CancellationTokenSource.CreateLinkedTokenSource(ct);
        cts.CancelAfter(timeout);
        return cts;
    }

    private static string DescribeCallError(TimeSpan timeout, CancellationToken ct, CancellationTokenSource deadlineCts)
    {
        // 分两种，别混成一句「任务已取消」：调用方主动取消，还是到点没回话。
        // ⚠️ 不能只看异常类型：HttpClient 到期和外部取消都抛 TaskCanceledException
        //    ⇒ 只能看**哪个源被标记了**。
        if (ct.IsCancellationRequested) return "请求已取消";
        if (deadlineCts.IsCancellationRequested) return $"请求超时（{timeout.TotalSeconds:0.#} 秒内控制面未应答）";
        return "请求已取消";
    }

    public async Task<ControlHealthResponse?> ProbeHealthAsync(CancellationToken ct = default)
    {
        try
        {
            using var cts = WithDeadline(HealthTimeout, ct);
            using var resp = await _http.GetAsync("/health", cts.Token);
            if (!resp.IsSuccessStatusCode) return null;
            var body = await resp.Content.ReadFromJsonAsync<ControlHealthResponse>(JsonOpts, cts.Token);
            return body?.Service == "console-supervisor" ? body : null;
        }
        catch
        {
            return null;
        }
    }

    public async Task<ApiCallResult<SupervisorStatus>> GetStatusAsync(CancellationToken ct = default)
        => await GetAsync<SupervisorStatus>("/status", ReadTimeout, ct);

    public async Task<ApiCallResult<SupervisorStatus>> EnsureAsync(CancellationToken ct = default)
    {
        var alive = await ProbeHealthAsync(ct);
        if (alive is null)
        {
            var launched = await LaunchSupervisorDetachedAsync(ct);
            if (!launched.Ok)
            {
                return new ApiCallResult<SupervisorStatus> { Ok = false, Error = launched.Error };
            }
        }

        // 期限在 PostAsync 里按 EnsureTimeout 建链接源，这里不再自己 CancelAfter。
        return await PostAsync<SupervisorStatus>("/ensure", new { }, EnsureTimeout, ct);
    }

    public async Task<ApiCallResult<SupervisorStatus>> StopAllAsync(CancellationToken ct = default)
        => await PostAsync<SupervisorStatus>("/stop", new { }, StopTimeout, ct);

    public async Task<ApiCallResult<SupervisorStatus>> RetryServiceAsync(string service, CancellationToken ct = default)
        => await PostAsync<SupervisorStatus>("/retry", new { service }, RetryTimeout, ct);

    public async Task<ApiCallResult<AgentsResponse>> GetAgentsAsync(CancellationToken ct = default)
        => await GetAsync<AgentsResponse>("/agents", ReadTimeout, ct);

    public async Task<ApiCallResult<JsonElement>> UpsertAgentNickAsync(string agentId, string nick, CancellationToken ct = default)
        => await PostAsync<JsonElement>("/agents", new { id = agentId, nick }, ReadTimeout, ct);

    public async Task<ApiCallResult<SessionsResponse>> GetSessionsAsync(string agentId, CancellationToken ct = default)
        => await GetAsync<SessionsResponse>($"/sessions?agentId={Uri.EscapeDataString(agentId)}", ReadTimeout, ct);

    public async Task<ApiCallResult<BindingsResponse>> GetBindingsAsync(CancellationToken ct = default)
        => await GetAsync<BindingsResponse>("/bindings", ReadTimeout, ct);

    public async Task<ApiCallResult<BindingMutationResponse>> BindSessionAsync(
        string agentId,
        string purpose,
        string sessionId,
        string? workspace,
        string? host,
        int? expectedVersion,
        CancellationToken ct = default)
    {
        var payload = new Dictionary<string, object?>
        {
            ["agentId"] = agentId,
            ["purpose"] = purpose,
            ["sessionId"] = sessionId,
            ["workspace"] = workspace ?? string.Empty,
            ["host"] = host ?? string.Empty
        };
        if (expectedVersion.HasValue)
        {
            payload["expectedVersion"] = expectedVersion.Value;
        }

        return await SendMutationAsync(HttpMethod.Post, "/bindings", payload, ReadTimeout, ct);
    }

    public async Task<ApiCallResult<BindingMutationResponse>> UnbindSessionAsync(
        string agentId,
        string purpose,
        int? expectedVersion,
        CancellationToken ct = default)
    {
        var payload = new Dictionary<string, object?>
        {
            ["agentId"] = agentId,
            ["purpose"] = purpose
        };
        if (expectedVersion.HasValue)
        {
            payload["expectedVersion"] = expectedVersion.Value;
        }

        return await SendMutationAsync(HttpMethod.Delete, "/bindings", payload, ReadTimeout, ct);
    }

    public async Task<ApiCallResult<LogsResponse>> GetLogsAsync(
        long sinceSeq,
        string? service = null,
        string? level = null,
        int limit = 300,
        CancellationToken ct = default)
    {
        var qs = new List<string>
        {
            $"sinceSeq={sinceSeq}",
            $"limit={limit}"
        };
        if (!string.IsNullOrWhiteSpace(service) && service != "all")
        {
            qs.Add($"service={Uri.EscapeDataString(service)}");
        }
        if (!string.IsNullOrWhiteSpace(level) && level != "all")
        {
            qs.Add($"level={Uri.EscapeDataString(level)}");
        }

        return await GetAsync<LogsResponse>($"/logs?{string.Join("&", qs)}", ReadTimeout, ct);
    }

    private async Task<(bool Ok, string? Error)> LaunchSupervisorDetachedAsync(CancellationToken ct)
    {
        var profile = _config.Current;
        var supervisorEntry = Path.Combine(profile.RepoRoot, "supervisor", "index.mjs");
        if (!File.Exists(supervisorEntry))
        {
            return (false, $"找不到托管入口文件：{supervisorEntry}");
        }

        var dataRoot = profile.EffectiveDataRoot;
        var logDir = Path.Combine(dataRoot, "control", "logs");
        Directory.CreateDirectory(logDir);
        var logFile = Path.Combine(logDir, "supervisor.log");

        // Mirror shared/ensure.mjs: detached process with stdout/stderr redirected to file, never piped to the UI.
        var nodeExe = string.IsNullOrWhiteSpace(profile.NodeExecutable) ? "node" : profile.NodeExecutable;
        var quotedCmd = $"\"{nodeExe}\" \"{supervisorEntry}\" >> \"{logFile}\" 2>&1";

        var psi = new ProcessStartInfo
        {
            FileName = "cmd.exe",
            Arguments = $"/c {quotedCmd}",
            WorkingDirectory = profile.RepoRoot,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardInput = false,
            RedirectStandardOutput = false,
            RedirectStandardError = false
        };

        psi.Environment["CONSOLE_DATA_ROOT"] = dataRoot;
        psi.Environment["CONSOLE_PORT"] = profile.ControlPort.ToString();
        psi.Environment["OFFICE_PORT"] = profile.OfficePort.ToString();
        psi.Environment["MEM3_PORT"] = profile.MemoryPort.ToString();
        // ⚠️ 2026-12-05 补（修复方案第 2 块「备用启动完整传递全部服务端口」）：
        //    这条是 EnsureAsync → LaunchSupervisorDetachedAsync 那条备用启动路径，
        //    原来只传了三个端口，漏掉 BILI_PORT / DOUYIN_PORT，而另一条启动路径
        //    BackendProcessHost.cs 是传全的。两条路不一致 ⇒ 走备用启动拉起的实例，
        //    B 站/抖音会 fallback 到 shared/env.mjs 的默认 19394/19396，
        //    开发 profile 本该是 29394/29396，结果去抢生产端口。
        psi.Environment["BILI_PORT"] = profile.BiliPort.ToString();
        psi.Environment["DOUYIN_PORT"] = profile.DouyinPort.ToString();
        if (!string.IsNullOrWhiteSpace(profile.OfficeUiToken))
        {
            psi.Environment["OFFICE_UI_TOKEN"] = profile.OfficeUiToken;
        }

        try
        {
            Process.Start(psi);
        }
        catch (Exception ex)
        {
            return (false, $"拉起托管进程失败：{ex.Message}");
        }

        var deadline = DateTime.UtcNow.AddSeconds(35);
        while (DateTime.UtcNow < deadline && !ct.IsCancellationRequested)
        {
            await Task.Delay(400, ct);
            var health = await ProbeHealthAsync(ct);
            if (health is not null)
            {
                return (true, null);
            }
        }

        return (false, $"托管进程在 35 秒内未应答 /health（请检查 {logFile} 或端口 {profile.ControlPort} 是否被占用）");
    }

    private async Task<ApiCallResult<T>> GetAsync<T>(string path, TimeSpan timeout, CancellationToken ct)
    {
        using var cts = WithDeadline(timeout, ct);
        try
        {
            using var resp = await _http.GetAsync(path, cts.Token);
            var raw = await resp.Content.ReadAsStringAsync(cts.Token);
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
        catch (OperationCanceledException)
        {
            return new ApiCallResult<T> { Ok = false, Error = DescribeCallError(timeout, ct, cts) };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, Error = ex.Message };
        }
    }

    private async Task<ApiCallResult<T>> PostAsync<T>(string path, object body, TimeSpan timeout, CancellationToken ct)
    {
        using var cts = WithDeadline(timeout, ct);
        try
        {
            using var content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json");
            using var resp = await _http.PostAsync(path, content, cts.Token);
            var raw = await resp.Content.ReadAsStringAsync(cts.Token);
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
        catch (OperationCanceledException)
        {
            return new ApiCallResult<T> { Ok = false, Error = DescribeCallError(timeout, ct, cts) };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, Error = ex.Message };
        }
    }

    private async Task<ApiCallResult<BindingMutationResponse>> SendMutationAsync(
        HttpMethod method,
        string path,
        object body,
        TimeSpan timeout,
        CancellationToken ct)
    {
        using var cts = WithDeadline(timeout, ct);
        try
        {
            using var req = new HttpRequestMessage(method, path)
            {
                Content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json")
            };
            using var resp = await _http.SendAsync(req, cts.Token);
            var raw = await resp.Content.ReadAsStringAsync(cts.Token);
            var parsed = string.IsNullOrWhiteSpace(raw)
                ? null
                : JsonSerializer.Deserialize<BindingMutationResponse>(raw, JsonOpts);

            if (resp.StatusCode == HttpStatusCode.Conflict)
            {
                return new ApiCallResult<BindingMutationResponse>
                {
                    Ok = false,
                    StatusCode = 409,
                    Error = parsed?.Error ?? "绑定版本冲突（409），后端记录已被更新",
                    ConflictBody = parsed
                };
            }

            if (!resp.IsSuccessStatusCode || parsed?.Ok == false)
            {
                return new ApiCallResult<BindingMutationResponse>
                {
                    Ok = false,
                    StatusCode = (int)resp.StatusCode,
                    Error = parsed?.Error ?? ExtractError(raw, resp.ReasonPhrase),
                    ConflictBody = parsed
                };
            }

            return new ApiCallResult<BindingMutationResponse>
            {
                Ok = true,
                StatusCode = (int)resp.StatusCode,
                Data = parsed
            };
        }
        catch (OperationCanceledException)
        {
            return new ApiCallResult<BindingMutationResponse> { Ok = false, Error = DescribeCallError(timeout, ct, cts) };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<BindingMutationResponse> { Ok = false, Error = ex.Message };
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
                // Ignore JSON parse error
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
