using System.Text.Json;
using System.Text.Json.Serialization;

namespace UnifiedConsole.Desktop.Models;

public sealed class BiliCredentialStatus
{
    [JsonPropertyName("loggedIn")]
    public bool LoggedIn { get; set; }

    [JsonPropertyName("savedAt")]
    public string? SavedAt { get; set; }

    [JsonPropertyName("hasSessData")]
    public bool HasSessData { get; set; }

    [JsonPropertyName("hasBiliJct")]
    public bool HasBiliJct { get; set; }
}

public sealed class BiliSwitchMeta
{
    [JsonPropertyName("label")]
    public string Label { get; set; } = string.Empty;

    [JsonPropertyName("what")]
    public string What { get; set; } = string.Empty;
}

public sealed class BiliStatusResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("service")]
    public string Service { get; set; } = string.Empty;

    [JsonPropertyName("credential")]
    public BiliCredentialStatus? Credential { get; set; }

    [JsonPropertyName("uptimeMs")]
    public long UptimeMs { get; set; }

    [JsonPropertyName("config")]
    public Dictionary<string, JsonElement>? Config { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliConfigResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("config")]
    public Dictionary<string, JsonElement>? Config { get; set; }

    [JsonPropertyName("switches")]
    public Dictionary<string, BiliSwitchMeta>? Switches { get; set; }

    [JsonPropertyName("changed")]
    public List<string>? Changed { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliVideoCardItem
{
    [JsonPropertyName("bvid")]
    public string Bvid { get; set; } = string.Empty;

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("author")]
    public string Author { get; set; } = string.Empty;

    [JsonPropertyName("play")]
    public long Play { get; set; }

    [JsonPropertyName("danmaku")]
    public long Danmaku { get; set; }

    [JsonPropertyName("duration")]
    public JsonElement Duration { get; set; }

    [JsonPropertyName("pubdate")]
    public long Pubdate { get; set; }

    [JsonPropertyName("cover")]
    public string Cover { get; set; } = string.Empty;

    [JsonPropertyName("reason")]
    public string? Reason { get; set; }

    [JsonIgnore]
    public string CoverProxyUrl { get; set; } = string.Empty;

    [JsonIgnore]
    public string DurationDisplay
    {
        get
        {
            if (Duration.ValueKind == JsonValueKind.String)
            {
                return Duration.GetString() ?? string.Empty;
            }
            if (Duration.ValueKind == JsonValueKind.Number && Duration.TryGetInt64(out var secs) && secs > 0)
            {
                var ts = TimeSpan.FromSeconds(secs);
                return ts.TotalHours >= 1
                    ? $"{(int)ts.TotalHours}:{ts.Minutes:D2}:{ts.Seconds:D2}"
                    : $"{ts.Minutes}:{ts.Seconds:D2}";
            }
            return string.Empty;
        }
    }

    [JsonIgnore]
    public string PlayDisplay => Play >= 10000 ? $"{Play / 10000.0:F1}万" : Play.ToString();

    [JsonIgnore]
    public string MetaLine
    {
        get
        {
            var parts = new List<string>();
            if (!string.IsNullOrWhiteSpace(Author)) parts.Add($"UP: {Author}");
            if (Play > 0) parts.Add($"播放 {PlayDisplay}");
            if (Danmaku > 0) parts.Add($"弹幕 {Danmaku}");
            if (!string.IsNullOrWhiteSpace(DurationDisplay)) parts.Add(DurationDisplay);
            return string.Join("  ·  ", parts);
        }
    }
}

public sealed class BiliRecommendResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("freshIdx")]
    public int FreshIdx { get; set; }

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("loggedIn")]
    public bool LoggedIn { get; set; }

    [JsonPropertyName("note")]
    public string? Note { get; set; }

    [JsonPropertyName("videos")]
    public List<BiliVideoCardItem> Videos { get; set; } = [];

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliSearchResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("keyword")]
    public string Keyword { get; set; } = string.Empty;

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("videos")]
    public List<BiliVideoCardItem> Videos { get; set; } = [];

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliVideoOwner
{
    [JsonPropertyName("mid")]
    public long Mid { get; set; }

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;
}

public sealed class BiliVideoStat
{
    [JsonPropertyName("view")]
    public long View { get; set; }

    [JsonPropertyName("like")]
    public long Like { get; set; }

    [JsonPropertyName("coin")]
    public long Coin { get; set; }

    [JsonPropertyName("favorite")]
    public long Favorite { get; set; }

    [JsonPropertyName("reply")]
    public long Reply { get; set; }

    [JsonPropertyName("danmaku")]
    public long Danmaku { get; set; }
}

public sealed class BiliVideoDetailResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("bvid")]
    public string Bvid { get; set; } = string.Empty;

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("desc")]
    public string Desc { get; set; } = string.Empty;

    [JsonPropertyName("cover")]
    public string Cover { get; set; } = string.Empty;

    [JsonPropertyName("duration")]
    public long Duration { get; set; }

    [JsonPropertyName("owner")]
    public BiliVideoOwner? Owner { get; set; }

    [JsonPropertyName("stat")]
    public BiliVideoStat? Stat { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliSubtitleResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("langDoc")]
    public string? LangDoc { get; set; }

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("text")]
    public string? Text { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliCommentItem
{
    [JsonPropertyName("user")]
    public string User { get; set; } = string.Empty;

    [JsonPropertyName("like")]
    public long Like { get; set; }

    [JsonPropertyName("text")]
    public string Text { get; set; } = string.Empty;

    [JsonPropertyName("replyCount")]
    public long ReplyCount { get; set; }
}

public sealed class BiliCommentsResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("comments")]
    public List<BiliCommentItem> Comments { get; set; } = [];

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliDanmakuResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("text")]
    public string? Text { get; set; }

    [JsonPropertyName("items")]
    public List<JsonElement>? Items { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliQrResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("qrcodeKey")]
    public string QrcodeKey { get; set; } = string.Empty;

    [JsonPropertyName("url")]
    public string Url { get; set; } = string.Empty;

    [JsonPropertyName("hint")]
    public string Hint { get; set; } = string.Empty;

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}

public sealed class BiliQrPollResponse
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("status")]
    public string Status { get; set; } = string.Empty;

    [JsonPropertyName("savedAt")]
    public string? SavedAt { get; set; }

    [JsonPropertyName("uname")]
    public string? Uname { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }
}
