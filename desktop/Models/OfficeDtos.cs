namespace UnifiedConsole.Desktop.Models;

public sealed class OfficeCallResponse<T>
{
    [JsonPropertyName("ok")]
    public bool Ok { get; set; }

    [JsonPropertyName("data")]
    public T? Data { get; set; }

    [JsonPropertyName("error")]
    public string? Error { get; set; }

    [JsonPropertyName("notify")]
    public string? Notify { get; set; }
}

public sealed class OfficeMembersData
{
    [JsonPropertyName("members")]
    public List<OfficeMember> Members { get; set; } = new();
}

public sealed class OfficeMember
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string? Name { get; set; }

    [JsonPropertyName("nick")]
    public string? Nick { get; set; }

    [JsonPropertyName("joined")]
    public string? Joined { get; set; }

    [JsonPropertyName("model")]
    public string? Model { get; set; }

    [JsonPropertyName("icon")]
    public string? Icon { get; set; }

    [JsonPropertyName("host")]
    public string? Host { get; set; }

    [JsonPropertyName("hostAt")]
    public string? HostAt { get; set; }

    [JsonPropertyName("presence")]
    public string? Presence { get; set; }

    [JsonPropertyName("busy")]
    public string? Busy { get; set; }

    [JsonPropertyName("connected")]
    public bool Connected { get; set; }

    [JsonPropertyName("offlineReason")]
    public string? OfflineReason { get; set; }

    [JsonPropertyName("calling")]
    public bool Calling { get; set; }

    [JsonPropertyName("aliveViaMcp")]
    public bool AliveViaMcp { get; set; }
}

public sealed class OfficeMessagesData
{
    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("messages")]
    public List<OfficeMessage> Messages { get; set; } = new();
}

public sealed class OfficeMessage
{
    [JsonPropertyName("seq")]
    public long Seq { get; set; }

    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("source")]
    public string Source { get; set; } = string.Empty;

    [JsonPropertyName("specversion")]
    public string? SpecVersion { get; set; }

    [JsonPropertyName("type")]
    public string Type { get; set; } = "chat.message";

    [JsonPropertyName("to")]
    public List<string>? To { get; set; }

    [JsonPropertyName("time")]
    public string? Time { get; set; }

    [JsonPropertyName("inreplyto")]
    public string? InReplyTo { get; set; }

    [JsonPropertyName("data")]
    public JsonElement Data { get; set; }
}

public sealed class OfficeTasksData
{
    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("tasks")]
    public List<OfficeTask> Tasks { get; set; } = new();
}

public sealed class OfficeTask
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("date")]
    public string? Date { get; set; }

    [JsonPropertyName("byBoss")]
    public bool ByBoss { get; set; }

    [JsonPropertyName("title")]
    public string Title { get; set; } = string.Empty;

    [JsonPropertyName("note")]
    public string? Note { get; set; }

    [JsonPropertyName("from")]
    public string? From { get; set; }

    [JsonPropertyName("closed")]
    public bool Closed { get; set; }

    [JsonPropertyName("closedAt")]
    public string? ClosedAt { get; set; }

    [JsonPropertyName("closedBy")]
    public string? ClosedBy { get; set; }

    [JsonPropertyName("rounds")]
    public int Rounds { get; set; }

    [JsonPropertyName("subtasks")]
    public List<OfficeSubtask> Subtasks { get; set; } = new();
}

public sealed class OfficeSubtask
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = string.Empty;

    [JsonPropertyName("to")]
    public string To { get; set; } = string.Empty;

    [JsonPropertyName("timeout")]
    public int? Timeout { get; set; }

    [JsonPropertyName("heavy")]
    public bool Heavy { get; set; }

    [JsonPropertyName("note")]
    public string? Note { get; set; }

    [JsonPropertyName("state")]
    public string State { get; set; } = string.Empty;

    [JsonPropertyName("stateUpdatedAt")]
    public string? StateUpdatedAt { get; set; }

    [JsonPropertyName("rounds")]
    public int Rounds { get; set; }
}

public sealed class OfficeAlertsData
{
    [JsonPropertyName("date")]
    public string? Date { get; set; }

    [JsonPropertyName("count")]
    public int Count { get; set; }

    [JsonPropertyName("alerts")]
    public List<OfficeAlert> Alerts { get; set; } = new();
}

public sealed class OfficeAlert
{
    [JsonPropertyName("kind")]
    public string Kind { get; set; } = string.Empty;

    [JsonPropertyName("subId")]
    public string? SubId { get; set; }

    [JsonPropertyName("taskId")]
    public string? TaskId { get; set; }

    [JsonPropertyName("to")]
    public string? To { get; set; }

    [JsonPropertyName("time")]
    public string? Time { get; set; }

    [JsonPropertyName("text")]
    public string Text { get; set; } = string.Empty;
}

public sealed class SendMessageResult
{
    [JsonPropertyName("delivered")]
    public List<DeliveryReceipt>? Delivered { get; set; }

    [JsonPropertyName("silent")]
    public List<DeliveryReceipt>? Silent { get; set; }

    [JsonPropertyName("skipped")]
    public List<DeliveryReceipt>? Skipped { get; set; }

    [JsonPropertyName("message")]
    public OfficeMessage? Message { get; set; }
}

public sealed class DeliveryReceipt
{
    [JsonPropertyName("to")]
    public string? To { get; set; }

    [JsonPropertyName("memberId")]
    public string? MemberId { get; set; }

    [JsonPropertyName("sessionId")]
    public string? SessionId { get; set; }

    [JsonPropertyName("reason")]
    public string? Reason { get; set; }
}

public sealed class FileInboxItem
{
    public string Id { get; init; } = string.Empty;
    public string FileName { get; init; } = string.Empty;
    public string FilePath { get; init; } = string.Empty;
    public string SenderId { get; init; } = string.Empty;
    public string SenderName { get; init; } = string.Empty;
    public string TargetsText { get; init; } = string.Empty;
    public string TimeText { get; init; } = string.Empty;
    public string Summary { get; init; } = string.Empty;
    public string? InlineContent { get; init; }
    public bool ExistsOnDisk { get; init; }
    public bool IsImage { get; init; }
    public long MessageSeq { get; init; }
}
