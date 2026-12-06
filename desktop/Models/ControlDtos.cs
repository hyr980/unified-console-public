namespace UnifiedConsole.Desktop.Models;

public sealed class ControlHealthResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("service")]
    public string? Service { get; set; }

    [JsonPropertyName("instanceId")]
    public string? InstanceId { get; set; }

    [JsonPropertyName("uptimeMs")]
    public long UptimeMs { get; set; }

    [JsonPropertyName("allReady")]
    public bool AllReady { get; set; }
}

public sealed class SupervisorStatus
{
    [JsonPropertyName("instanceId")]
    public string InstanceId { get; set; } = string.Empty;

    [JsonPropertyName("startedAt")]
    public string? StartedAt { get; set; }

    [JsonPropertyName("uptimeMs")]
    public long UptimeMs { get; set; }

    [JsonPropertyName("dataRoot")]
    public string DataRoot { get; set; } = string.Empty;

    [JsonPropertyName("services")]
    public SupervisorServices Services { get; set; } = new();

    [JsonPropertyName("allReady")]
    public bool AllReady { get; set; }
}

public sealed class SupervisorServices
{
    [JsonPropertyName("office")]
    public ServiceStatus Office { get; set; } = new();

    [JsonPropertyName("memory")]
    public ServiceStatus Memory { get; set; } = new();
}

public sealed class ServiceStatus
{
    [JsonPropertyName("phase")]
    public string Phase { get; set; } = "idle";

    [JsonPropertyName("port")]
    public int Port { get; set; }

    [JsonPropertyName("pid")]
    public int? Pid { get; set; }

    [JsonPropertyName("backendPid")]
    public int? BackendPid { get; set; }

    [JsonPropertyName("startedAt")]
    public string? StartedAt { get; set; }

    [JsonPropertyName("readyAt")]
    public string? ReadyAt { get; set; }

    [JsonPropertyName("failures")]
    public int Failures { get; set; }

    [JsonPropertyName("totalRestarts")]
    public int TotalRestarts { get; set; }

    [JsonPropertyName("lastError")]
    public string LastError { get; set; } = string.Empty;
}

public sealed class AgentsResponse
{
    [JsonPropertyName("agents")]
    public List<AgentRecord> Agents { get; set; } = new();
}

public sealed class AgentRecord
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("nick")]
    public string? Nick { get; set; }

    [JsonPropertyName("model")]
    public string? Model { get; set; }

    [JsonPropertyName("hostName")]
    public string? HostName { get; set; }

    [JsonPropertyName("hosts")]
    public Dictionary<string, AgentHostInfo>? Hosts { get; set; }

    [JsonPropertyName("firstSeenAt")]
    public string? FirstSeenAt { get; set; }

    [JsonPropertyName("lastSeenAt")]
    public string? LastSeenAt { get; set; }

    [JsonIgnore]
    public string DisplayName => !string.IsNullOrWhiteSpace(Nick) ? Nick! : Id;
}

public sealed class AgentHostInfo
{
    [JsonPropertyName("firstSeenAt")]
    public string? FirstSeenAt { get; set; }

    [JsonPropertyName("lastSeenAt")]
    public string? LastSeenAt { get; set; }

    [JsonPropertyName("pid")]
    public int? Pid { get; set; }

    [JsonPropertyName("profile")]
    public string? Profile { get; set; }
}

public sealed class SessionsResponse
{
    [JsonPropertyName("sessions")]
    public List<SessionRecord> Sessions { get; set; } = new();
}

public sealed class SessionRecord
{
    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    [JsonPropertyName("sessionId")]
    public string SessionId { get; set; } = string.Empty;

    [JsonPropertyName("workspace")]
    public string Workspace { get; set; } = string.Empty;

    [JsonPropertyName("host")]
    public string Host { get; set; } = string.Empty;

    [JsonPropertyName("firstSeenAt")]
    public string? FirstSeenAt { get; set; }

    [JsonPropertyName("lastSeenAt")]
    public string? LastSeenAt { get; set; }

    [JsonIgnore]
    public string DisplayLabel
    {
        get
        {
            var shortId = SessionId.Length > 20 ? SessionId[..18] + "…" : SessionId;
            var ws = string.IsNullOrWhiteSpace(Workspace) ? "无工作区" : Path.GetFileName(Workspace.TrimEnd('\\', '/'));
            if (string.IsNullOrWhiteSpace(ws)) ws = Workspace;
            var hostPart = string.IsNullOrWhiteSpace(Host) ? string.Empty : $" @ {Host}";
            return $"{shortId}  ({ws}{hostPart})";
        }
    }
}

public sealed class BindingsResponse
{
    [JsonPropertyName("bindings")]
    public List<BindingRecord> Bindings { get; set; } = new();
}

public sealed class BindingMutationResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("binding")]
    public BindingRecord? Binding { get; set; }

    [JsonPropertyName("cleared")]
    public bool Cleared { get; set; }

    [JsonPropertyName("code")]
    public string? Code { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }

    [JsonPropertyName("current")]
    public BindingRecord? Current { get; set; }
}

public sealed class BindingRecord
{
    [JsonPropertyName("agentId")]
    public string AgentId { get; set; } = string.Empty;

    [JsonPropertyName("purpose")]
    public string Purpose { get; set; } = "office";

    [JsonPropertyName("sessionId")]
    public string SessionId { get; set; } = string.Empty;

    [JsonPropertyName("host")]
    public string Host { get; set; } = string.Empty;

    [JsonPropertyName("workspace")]
    public string Workspace { get; set; } = string.Empty;

    [JsonPropertyName("version")]
    public int Version { get; set; }

    [JsonPropertyName("firstBoundAt")]
    public string? FirstBoundAt { get; set; }

    [JsonPropertyName("boundAt")]
    public string? BoundAt { get; set; }
}

public sealed class LogsResponse
{
    [JsonPropertyName("lines")]
    public List<LogLine> Lines { get; set; } = new();

    [JsonPropertyName("lastSeq")]
    public long LastSeq { get; set; }

    [JsonPropertyName("dropped")]
    public int Dropped { get; set; }
}

public sealed class LogLine
{
    [JsonPropertyName("seq")]
    public long Seq { get; set; }

    [JsonPropertyName("ts")]
    public string Ts { get; set; } = string.Empty;

    [JsonPropertyName("level")]
    public string Level { get; set; } = "info";

    [JsonPropertyName("service")]
    public string Service { get; set; } = string.Empty;

    [JsonPropertyName("message")]
    public string Message { get; set; } = string.Empty;

    [JsonIgnore]
    public string ShortTime
    {
        get
        {
            if (DateTimeOffset.TryParse(Ts, out var dto))
            {
                return dto.ToLocalTime().ToString("HH:mm:ss.fff");
            }
            return Ts;
        }
    }
}
