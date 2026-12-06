using System.Text.RegularExpressions;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

/// <summary>
/// Pure frontend intelligence for the Discord-style Office feed:
/// - Extracts concise 1-3 line summaries & Markdown section headings
/// - Collapses long walls of text into Discord Embed cards
/// - Extracts .md / local file references & image paths for inline thumbnails and the File Inbox
/// </summary>
public static partial class MessageEnricher
{
    private static readonly HashSet<string> ImageExts = new(StringComparer.OrdinalIgnoreCase)
    {
        ".png", ".jpg", ".jpeg", ".webp", ".gif", ".bmp"
    };

    private static readonly HashSet<string> DocExts = new(StringComparer.OrdinalIgnoreCase)
    {
        ".md", ".txt", ".json", ".log", ".cs", ".xaml", ".mjs", ".js", ".ts", ".ps1"
    };

    [GeneratedRegex(@"([A-Za-z]:\\[^\r\n""'<>|\[\]\(\)]+\.(?:md|txt|json|log|png|jpe?g|webp|gif|bmp|cs|xaml|mjs|js))", RegexOptions.IgnoreCase)]
    private static partial Regex WinPathRegex();

    [GeneratedRegex(@"\[([^\]]+)\]\(([^)]+)\)", RegexOptions.IgnoreCase)]
    private static partial Regex MdLinkRegex();

    [GeneratedRegex(@"^#{1,3}\s+(.+)$", RegexOptions.Multiline)]
    private static partial Regex HeadingRegex();

    public static string ExtractText(OfficeMessage msg)
    {
        if (msg.Data.ValueKind == JsonValueKind.String)
        {
            return msg.Data.GetString() ?? string.Empty;
        }
        if (msg.Data.ValueKind == JsonValueKind.Object)
        {
            if (msg.Data.TryGetProperty("text", out var t) && t.ValueKind == JsonValueKind.String)
                return t.GetString() ?? string.Empty;
            if (msg.Data.TryGetProperty("note", out var n) && n.ValueKind == JsonValueKind.String)
                return n.GetString() ?? string.Empty;
            if (msg.Data.TryGetProperty("title", out var title) && title.ValueKind == JsonValueKind.String)
                return title.GetString() ?? string.Empty;
            return msg.Data.GetRawText();
        }
        return msg.Data.ToString();
    }

    /// <summary>
    /// 把账本里的 time 解析成本地时间。
    /// ⚠️ 2026-11-22 修：原来只试 <see cref="DateTimeOffset.TryParse"/>，而后端写的时间戳
    /// 绝大多数是 <c>20261122053554</c> 这种 **14 位本地秒串** —— .NET **解析不出来**
    /// （实测 TryParse 回 false）⇒ 一路掉到 id 里找 epoch，找不到就显示 <c>#163</c>。
    /// 表面症状是"消息在流里，但时间是 #编号"。⇒ 先专门认 14 位那种。
    /// </summary>
    public static bool TryParseOfficeTime(string? raw, out DateTimeOffset result)
    {
        result = default;
        if (string.IsNullOrWhiteSpace(raw)) return false;
        var s = raw.Trim();

        // ① 14 位本地秒串：YYYYMMDDHHMMSS（后端 stampNow / 前端写信封都是这个）
        if (s.Length == 14 && s.All(char.IsAsciiDigit)
            && int.TryParse(s.AsSpan(0, 4), out var y)
            && int.TryParse(s.AsSpan(4, 2), out var mo)
            && int.TryParse(s.AsSpan(6, 2), out var d)
            && int.TryParse(s.AsSpan(8, 2), out var h)
            && int.TryParse(s.AsSpan(10, 2), out var mi)
            && int.TryParse(s.AsSpan(12, 2), out var se)
            && mo is >= 1 and <= 12 && d is >= 1 and <= 31 && h < 24 && mi < 60 && se < 60)
        {
            // 本地时间（后端写的就是本机时钟），不带偏移
            result = new DateTimeOffset(new DateTime(y, mo, d, h, mi, se, DateTimeKind.Local));
            return true;
        }

        // ② ISO / 其它可解析格式（系统代发那几条是 2026-11-21T13:50:49.408Z）
        if (DateTimeOffset.TryParse(s, out var parsed))
        {
            result = parsed;
            return true;
        }
        return false;
    }

    public static string ExtractTimeText(OfficeMessage msg)
    {
        if (TryParseOfficeTime(msg.Time, out var dto))
        {
            return dto.ToLocalTime().ToString("HH:mm");
        }
        // Fallback: msg-1794921529342-w1t7jj carries epoch ms in id
        var parts = msg.Id.Split('-');
        if (parts.Length >= 2 && long.TryParse(parts[1], out var ms) && ms > 1_000_000_000_000)
        {
            try
            {
                return DateTimeOffset.FromUnixTimeMilliseconds(ms).ToLocalTime().ToString("HH:mm");
            }
            catch
            {
                // Ignore invalid epoch
            }
        }
        return $"#{msg.Seq}";
    }

    public static (bool IsLong, string ShortPreview, List<string> Headings, int TotalLines) Summarize(string rawText)
    {
        if (string.IsNullOrWhiteSpace(rawText))
        {
            return (false, "(空消息)", [], 0);
        }

        var normalized = rawText.Replace("\r\n", "\n").Trim();
        var lines = normalized.Split('\n');
        var headings = HeadingRegex().Matches(normalized)
            .Select(m => m.Groups[1].Value.Trim())
            .Where(h => !string.IsNullOrWhiteSpace(h))
            .Take(4)
            .ToList();

        var isLong = lines.Length > 4 || normalized.Length > 210;
        if (!isLong)
        {
            return (false, normalized, headings, lines.Length);
        }

        var previewLines = lines
            .Where(l => !string.IsNullOrWhiteSpace(l))
            .Take(3)
            .Select(l => l.TrimStart('#', ' '))
            .ToList();

        var preview = string.Join("\n", previewLines);
        if (preview.Length > 180)
        {
            preview = preview[..177] + "...";
        }

        return (true, preview, headings, lines.Length);
    }

    public static (List<string> DocPaths, List<string> ImagePaths) ExtractAttachments(string rawText, string repoRoot)
    {
        var docs = new LinkedHashSetWrapper();
        var imgs = new LinkedHashSetWrapper();

        foreach (Match m in MdLinkRegex().Matches(rawText))
        {
            var rawPath = m.Groups[2].Value.Trim();
            if (rawPath.StartsWith("file:///", StringComparison.OrdinalIgnoreCase))
            {
                rawPath = rawPath[8..].Replace('/', '\\');
            }
            ClassifyPath(rawPath, repoRoot, docs, imgs);
        }

        foreach (Match m in WinPathRegex().Matches(rawText))
        {
            ClassifyPath(m.Groups[1].Value.Trim(), repoRoot, docs, imgs);
        }

        return (docs.Items, imgs.Items);
    }

    private static void ClassifyPath(string rawPath, string repoRoot, LinkedHashSetWrapper docs, LinkedHashSetWrapper imgs)
    {
        if (string.IsNullOrWhiteSpace(rawPath) || rawPath.StartsWith("http", StringComparison.OrdinalIgnoreCase))
            return;

        var candidate = rawPath.Trim('`', '"', '\'');
        if (!Path.IsPathRooted(candidate) && !string.IsNullOrWhiteSpace(repoRoot))
        {
            candidate = Path.GetFullPath(Path.Combine(repoRoot, candidate));
        }

        var ext = Path.GetExtension(candidate);
        if (ImageExts.Contains(ext))
        {
            imgs.Add(candidate);
        }
        else if (DocExts.Contains(ext))
        {
            docs.Add(candidate);
        }
    }

    private sealed class LinkedHashSetWrapper
    {
        private readonly HashSet<string> _seen = new(StringComparer.OrdinalIgnoreCase);
        public List<string> Items { get; } = [];
        public void Add(string val)
        {
            if (_seen.Add(val)) Items.Add(val);
        }
    }
}
