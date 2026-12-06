using System.IO;
using System.Text.Json;
using System.Windows.Media;
using System.Windows.Media.Imaging;

namespace UnifiedConsole.Desktop.Services;

/// <summary>
/// 本地持久化成员自定义头像（PNG base64）以及前端自定义昵称（优先于后端默认名）。
/// 非 boss 成员保存昵称时仍会同步一份给控制面 POST /agents。
/// </summary>
public sealed class MemberProfileStore
{
    private readonly string _filePath;
    private readonly object _gate = new();
    private readonly Dictionary<string, MemberProfileEntry> _entries = new(StringComparer.OrdinalIgnoreCase);
    private readonly Dictionary<string, ImageSource> _imageCache = new(StringComparer.Ordinal);

    private sealed class MemberProfileEntry
    {
        public string? AvatarBase64 { get; set; }
        public string? LocalNick { get; set; }
    }

    public MemberProfileStore()
    {
        var dir = Path.Combine(
            Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData),
            "UnifiedConsole.Desktop");
        Directory.CreateDirectory(dir);
        _filePath = Path.Combine(dir, "member-profiles.json");
        Load();
    }

    public string? GetAvatarBase64(string memberId)
    {
        if (string.IsNullOrWhiteSpace(memberId)) return null;
        lock (_gate)
        {
            return _entries.TryGetValue(memberId, out var e) ? e.AvatarBase64 : null;
        }
    }

    public void SetAvatarBase64(string memberId, string? base64)
    {
        if (string.IsNullOrWhiteSpace(memberId)) return;
        lock (_gate)
        {
            if (!_entries.TryGetValue(memberId, out var e))
            {
                e = new MemberProfileEntry();
                _entries[memberId] = e;
            }
            e.AvatarBase64 = string.IsNullOrWhiteSpace(base64) ? null : base64.Trim();
            SaveLocked();
        }
    }

    public string? GetLocalNick(string memberId)
    {
        if (string.IsNullOrWhiteSpace(memberId)) return null;
        lock (_gate)
        {
            return _entries.TryGetValue(memberId, out var e) ? e.LocalNick : null;
        }
    }

    public void SetLocalNick(string memberId, string? nick)
    {
        if (string.IsNullOrWhiteSpace(memberId)) return;
        lock (_gate)
        {
            if (!_entries.TryGetValue(memberId, out var e))
            {
                e = new MemberProfileEntry();
                _entries[memberId] = e;
            }
            e.LocalNick = string.IsNullOrWhiteSpace(nick) ? null : nick.Trim();
            SaveLocked();
        }
    }

    public ImageSource? ResolveAvatarImage(string? localBase64, string? remoteIconBase64)
    {
        var raw = !string.IsNullOrWhiteSpace(localBase64) ? localBase64 : remoteIconBase64;
        if (string.IsNullOrWhiteSpace(raw)) return null;

        var clean = StripDataUrlPrefix(raw.Trim());
        lock (_gate)
        {
            if (_imageCache.TryGetValue(clean, out var cached))
            {
                return cached;
            }
        }

        try
        {
            var bytes = Convert.FromBase64String(clean);
            using var ms = new MemoryStream(bytes);
            var bmp = new BitmapImage();
            bmp.BeginInit();
            bmp.CacheOption = BitmapCacheOption.OnLoad;
            bmp.StreamSource = ms;
            bmp.EndInit();
            bmp.Freeze();

            lock (_gate)
            {
                _imageCache[clean] = bmp;
            }
            return bmp;
        }
        catch
        {
            return null;
        }
    }

    public static string EncodeAvatarFileToBase64(string filePath)
    {
        var src = new BitmapImage();
        src.BeginInit();
        src.CacheOption = BitmapCacheOption.OnLoad;
        src.UriSource = new Uri(filePath, UriKind.Absolute);
        src.EndInit();
        src.Freeze();

        const double maxEdge = 128.0;
        BitmapSource output = src;
        if (src.PixelWidth > maxEdge || src.PixelHeight > maxEdge)
        {
            var scale = Math.Min(maxEdge / src.PixelWidth, maxEdge / src.PixelHeight);
            var scaled = new TransformedBitmap(src, new ScaleTransform(scale, scale));
            scaled.Freeze();
            output = scaled;
        }

        var encoder = new PngBitmapEncoder();
        encoder.Frames.Add(BitmapFrame.Create(output));
        using var ms = new MemoryStream();
        encoder.Save(ms);
        return Convert.ToBase64String(ms.ToArray());
    }

    private static string StripDataUrlPrefix(string s)
    {
        const string marker = ";base64,";
        var idx = s.IndexOf(marker, StringComparison.OrdinalIgnoreCase);
        return idx >= 0 ? s[(idx + marker.Length)..] : s;
    }

    private void Load()
    {
        try
        {
            if (!File.Exists(_filePath)) return;
            var json = File.ReadAllText(_filePath);
            var dict = JsonSerializer.Deserialize<Dictionary<string, MemberProfileEntry>>(json);
            if (dict is null) return;
            foreach (var (k, v) in dict)
            {
                if (!string.IsNullOrWhiteSpace(k) && v is not null)
                {
                    _entries[k] = v;
                }
            }
        }
        catch
        {
            // Ignore corrupted local profile cache
        }
    }

    private void SaveLocked()
    {
        try
        {
            var json = JsonSerializer.Serialize(_entries, new JsonSerializerOptions { WriteIndented = true });
            File.WriteAllText(_filePath, json);
        }
        catch
        {
            // Ignore write errors
        }
    }
}
