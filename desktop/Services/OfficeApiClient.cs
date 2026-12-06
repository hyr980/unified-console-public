using System.Text;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

public sealed class OfficeApiClient : IDisposable
{
    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly ConsoleConfigService _config;
    private HttpClient _http;

    public OfficeApiClient(ConsoleConfigService config)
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
        BaseAddress = new Uri(profile.OfficeBaseUrl),
        Timeout = TimeSpan.FromSeconds(30)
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

    public Task<ApiCallResult<OfficeMembersData>> GetMembersAsync(CancellationToken ct = default)
        => CallToolAsync<OfficeMembersData>("get_members", new { }, ct);

    public Task<ApiCallResult<OfficeMessagesData>> ReadMessagesAsync(
        int limit = 200,
        string? member = null,
        string? date = null,
        CancellationToken ct = default)
    {
        var args = new Dictionary<string, object?> { ["limit"] = limit };
        if (!string.IsNullOrWhiteSpace(member)) args["member"] = member;
        if (!string.IsNullOrWhiteSpace(date)) args["date"] = date;
        return CallToolAsync<OfficeMessagesData>("read_messages", args, ct);
    }

    public Task<ApiCallResult<OfficeTasksData>> ListTasksAsync(CancellationToken ct = default)
        => CallToolAsync<OfficeTasksData>("list_tasks", new { }, ct);

    public Task<ApiCallResult<OfficeAlertsData>> ReadAlertsAsync(string? date = null, CancellationToken ct = default)
    {
        var args = string.IsNullOrWhiteSpace(date)
            ? new Dictionary<string, object?>()
            : new Dictionary<string, object?> { ["date"] = date };
        return CallToolAsync<OfficeAlertsData>("read_alerts", args, ct);
    }

    public Task<ApiCallResult<SendMessageResult>> SendChatMessageAsync(
        List<string> recipients,
        string text,
        string? inReplyTo = null,
        CancellationToken ct = default)
    {
        var stamp = DateTime.Now.ToString("yyyyMMddHHmmss");
        var id = $"msg-{DateTimeOffset.UtcNow.ToUnixTimeMilliseconds()}-{Guid.NewGuid().ToString("N")[..6]}";
        var envelope = new Dictionary<string, object?>
        {
            ["id"] = id,
            ["source"] = "boss",
            ["specversion"] = "1.0",
            ["type"] = "chat.message",
            ["time"] = stamp,
            ["to"] = recipients.Count == 0 ? new List<string> { "@all" } : recipients,
            ["data"] = new { text }
        };
        if (!string.IsNullOrWhiteSpace(inReplyTo))
        {
            envelope["inreplyto"] = inReplyTo;
        }

        return CallToolAsync<SendMessageResult>("send_message", new { memberId = "boss", envelope }, ct);
    }

    public Task<ApiCallResult<SendMessageResult>> SendTaskAssignAsync(
        string title,
        string targetAgentId,
        string note,
        int timeoutMinutes = 30,
        CancellationToken ct = default)
    {
        var now = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds();
        var stamp = DateTime.Now.ToString("yyyyMMddHHmmss");
        var rand = Guid.NewGuid().ToString("N")[..4];
        var mainTaskId = $"boss-{stamp}-{rand}";
        var msgId = $"msg-{now}-{rand}";
        var subId = $"{mainTaskId}-1";
        var safeTimeout = timeoutMinutes > 0 ? timeoutMinutes : 30;

        var envelope = new Dictionary<string, object?>
        {
            ["id"] = msgId,
            ["source"] = "boss",
            ["specversion"] = "1.0",
            ["type"] = "task.assign",
            ["time"] = stamp,
            ["to"] = new List<string> { targetAgentId },
            ["data"] = new
            {
                task = mainTaskId,
                title,
                note,
                subtasks = new[]
                {
                    new { id = subId, to = targetAgentId, timeout = safeTimeout, note }
                }
            }
        };

        return CallToolAsync<SendMessageResult>("send_message", new { memberId = "boss", envelope }, ct);
    }

    private async Task<ApiCallResult<T>> CallToolAsync<T>(string tool, object args, CancellationToken ct)
    {
        try
        {
            var body = new
            {
                memberId = "boss",
                tool,
                args
            };
            using var req = new HttpRequestMessage(HttpMethod.Post, "/api/call")
            {
                Content = new StringContent(JsonSerializer.Serialize(body), Encoding.UTF8, "application/json")
            };

            var uiToken = _config.Current.OfficeUiToken;
            if (!string.IsNullOrWhiteSpace(uiToken))
            {
                req.Headers.TryAddWithoutValidation("X-Office-UI", uiToken);
            }

            using var resp = await _http.SendAsync(req, ct);
            var raw = await resp.Content.ReadAsStringAsync(ct);

            var parsed = string.IsNullOrWhiteSpace(raw)
                ? null
                : JsonSerializer.Deserialize<OfficeCallResponse<T>>(raw, JsonOpts);

            if (!resp.IsSuccessStatusCode || parsed is null || !parsed.Ok)
            {
                return new ApiCallResult<T>
                {
                    Ok = false,
                    StatusCode = (int)resp.StatusCode,
                    Error = parsed?.Error ?? parsed?.Notify ?? (string.IsNullOrWhiteSpace(raw) ? resp.ReasonPhrase : raw)
                };
            }

            return new ApiCallResult<T>
            {
                Ok = true,
                StatusCode = (int)resp.StatusCode,
                Data = parsed.Data
            };
        }
        catch (Exception ex)
        {
            return new ApiCallResult<T> { Ok = false, Error = ex.Message };
        }
    }

    public void Dispose()
    {
        _config.ProfileChanged -= OnProfileChanged;
        _http.Dispose();
    }
}
