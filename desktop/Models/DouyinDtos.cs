using System.Text.Json;
using System.Text.Json.Serialization;

namespace UnifiedConsole.Desktop.Models;

public sealed class DouyinCliInfo
{
    [JsonPropertyName("installed")]
    public bool Installed { get; set; }

    [JsonPropertyName("path")]
    public string? Path { get; set; }

    [JsonPropertyName("version")]
    public string? Version { get; set; }
}

public sealed class DouyinQrInfo
{
    [JsonPropertyName("path")]
    public string? Path { get; set; }

    [JsonPropertyName("expiresAt")]
    public string? ExpiresAt { get; set; }
}

public sealed class DouyinSwitchMeta
{
    [JsonPropertyName("label")]
    public string Label { get; set; } = string.Empty;

    [JsonPropertyName("what")]
    public string What { get; set; } = string.Empty;
}

public sealed class DouyinStatusResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("service")]
    public string Service { get; set; } = string.Empty;

    [JsonPropertyName("cli")]
    public DouyinCliInfo? Cli { get; set; }

    [JsonPropertyName("uptimeMs")]
    public long UptimeMs { get; set; }

    [JsonPropertyName("config")]
    public Dictionary<string, JsonElement>? Config { get; set; }

    [JsonPropertyName("qr")]
    public DouyinQrInfo? Qr { get; set; }

    [JsonPropertyName("auth")]
    public JsonElement? Auth { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class DouyinConfigResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("config")]
    public Dictionary<string, JsonElement>? Config { get; set; }

    [JsonPropertyName("switches")]
    public Dictionary<string, DouyinSwitchMeta>? Switches { get; set; }

    [JsonPropertyName("changed")]
    public List<string>? Changed { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class DouyinGenericResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("data")]
    public JsonElement? Data { get; set; }

    [JsonPropertyName("text")]
    public string? Text { get; set; }

    [JsonPropertyName("code")]
    public string? Code { get; set; }

    [JsonPropertyName("error")]
    public JsonElement? Error { get; set; }

    public string? GetErrorText()
    {
        if (Error is null || Error.Value.ValueKind is JsonValueKind.Null or JsonValueKind.Undefined)
        {
            return null;
        }
        if (Error.Value.ValueKind == JsonValueKind.String)
        {
            return Error.Value.GetString();
        }
        if (Error.Value.ValueKind == JsonValueKind.Object)
        {
            if (Error.Value.TryGetProperty("message", out var msg) && msg.ValueKind == JsonValueKind.String)
            {
                return msg.GetString();
            }
            return Error.Value.GetRawText();
        }
        return Error.Value.ToString();
    }
}

public partial class DouyinSwitchItem : ObservableObject
{
    public string Key { get; init; } = string.Empty;
    public string Label { get; init; } = string.Empty;
    public string Description { get; init; } = string.Empty;

    [ObservableProperty]
    private bool _isEnabled;
}
