namespace UnifiedConsole.Desktop.Models;

public enum EnvironmentPreset
{
    Development,
    Production,
    Custom
}

public sealed class ConsoleProfile
{
    public EnvironmentPreset Preset { get; set; } = EnvironmentPreset.Development;
    public int ControlPort { get; set; } = 29395;
    public int OfficePort { get; set; } = 27887;
    public int MemoryPort { get; set; } = 29391;
    public int BiliPort { get; set; } = 29394;
    public int DouyinPort { get; set; } = 29396;
    public string RepoRoot { get; set; } = string.Empty;
    public string DataRoot { get; set; } = string.Empty;
    public string NodeExecutable { get; set; } = "node";
    public string OfficeUiToken { get; set; } = string.Empty;
    public bool UseDarkTheme { get; set; } = true;
    public bool UseMockFallbackWhenOffline { get; set; } = true;

    public string ControlBaseUrl => $"http://127.0.0.1:{ControlPort}";
    public string OfficeBaseUrl => $"http://127.0.0.1:{OfficePort}";
    public string MemoryBaseUrl => $"http://127.0.0.1:{MemoryPort}";
    public string BiliBaseUrl => $"http://127.0.0.1:{BiliPort}";
    public string DouyinBaseUrl => $"http://127.0.0.1:{DouyinPort}";

    public string EffectiveDataRoot => !string.IsNullOrWhiteSpace(DataRoot)
        ? DataRoot
        : Path.Combine(RepoRoot, Preset == EnvironmentPreset.Production ? "data" : Path.Combine(".dev", "data"));

    public ConsoleProfile Clone() => new()
    {
        Preset = Preset,
        ControlPort = ControlPort,
        OfficePort = OfficePort,
        MemoryPort = MemoryPort,
        BiliPort = BiliPort,
        DouyinPort = DouyinPort,
        RepoRoot = RepoRoot,
        DataRoot = DataRoot,
        NodeExecutable = NodeExecutable,
        OfficeUiToken = OfficeUiToken,
        UseDarkTheme = UseDarkTheme,
        UseMockFallbackWhenOffline = UseMockFallbackWhenOffline,
    };

    public static ConsoleProfile CreateDevelopment(string repoRoot) => new()
    {
        Preset = EnvironmentPreset.Development,
        ControlPort = 29395,
        OfficePort = 27887,
        MemoryPort = 29391,
        BiliPort = 29394,
        DouyinPort = 29396,
        RepoRoot = repoRoot,
        DataRoot = Path.Combine(repoRoot, ".dev", "data"),
        NodeExecutable = "node",
    };

    public static ConsoleProfile CreateProduction(string repoRoot) => new()
    {
        Preset = EnvironmentPreset.Production,
        ControlPort = 19395,
        OfficePort = 8787,
        MemoryPort = 19391,
        BiliPort = 19394,
        DouyinPort = 19396,
        RepoRoot = repoRoot,
        DataRoot = Path.Combine(repoRoot, "data"),
        NodeExecutable = "node",
    };
}
