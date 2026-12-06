using System.Windows.Media;
using System.Windows.Threading;
using Microsoft.Extensions.Configuration;
using Microsoft.Extensions.DependencyInjection;
using Microsoft.Extensions.Hosting;
using UnifiedConsole.Desktop.Services;
using UnifiedConsole.Desktop.ViewModels.Pages;
using UnifiedConsole.Desktop.ViewModels.Windows;
using UnifiedConsole.Desktop.Views.Pages;
using UnifiedConsole.Desktop.Views.Windows;
using Wpf.Ui;
using Wpf.Ui.Appearance;
using Wpf.Ui.DependencyInjection;

namespace UnifiedConsole.Desktop;

public partial class App
{
    private static readonly IHost _host = Host
        .CreateDefaultBuilder()
        .ConfigureAppConfiguration(c =>
        {
            var baseDir = Path.GetDirectoryName(AppContext.BaseDirectory);
            if (!string.IsNullOrWhiteSpace(baseDir))
            {
                c.SetBasePath(baseDir);
            }
        })
        .ConfigureServices((_, services) =>
        {
            services.AddNavigationViewPageProvider();
            services.AddHostedService<ApplicationHostService>();

            services.AddSingleton<IThemeService, ThemeService>();
            services.AddSingleton<ITaskBarService, TaskBarService>();
            services.AddSingleton<INavigationService, NavigationService>();

            services.AddSingleton<ConsoleConfigService>();
            services.AddSingleton<MemberProfileStore>();
            services.AddSingleton<ControlApiClient>();
            services.AddSingleton<BackendProcessHost>();
            services.AddSingleton<OfficeApiClient>();
            services.AddSingleton<MemoryApiClient>();
            services.AddSingleton<BiliApiClient>();
            services.AddSingleton<DouyinApiClient>();
            services.AddSingleton<MockDataService>();
            services.AddSingleton<NavigationContextService>();

            services.AddSingleton<INavigationWindow, MainWindow>();
            services.AddSingleton<MainWindowViewModel>();

            services.AddSingleton<OverviewPage>();
            services.AddSingleton<OverviewViewModel>();
            services.AddSingleton<OfficePage>();
            services.AddSingleton<OfficeViewModel>();
            services.AddSingleton<MemoryPage>();
            services.AddSingleton<MemoryViewModel>();
            services.AddSingleton<BiliPage>();
            services.AddSingleton<BiliViewModel>();
            services.AddSingleton<DouyinPage>();
            services.AddSingleton<DouyinViewModel>();
            services.AddSingleton<EmotionPage>();
            services.AddSingleton<EmotionViewModel>();
            services.AddSingleton<LogsPage>();
            services.AddSingleton<LogsViewModel>();
            services.AddSingleton<SettingsPage>();
            services.AddSingleton<SettingsViewModel>();
        })
        .Build();

    public static IServiceProvider Services => _host.Services;

    private async void OnStartup(object sender, StartupEventArgs e)
    {
        if (e.Args.Contains("--smoke-api", StringComparer.OrdinalIgnoreCase))
        {
            var code = await RunReadOnlyApiSmokeAsync();
            Environment.Exit(code);
            return;
        }

        if (e.Args.Contains("--smoke-write", StringComparer.OrdinalIgnoreCase))
        {
            var code = await RunIsolatedWriteSmokeAsync();
            Environment.Exit(code);
            return;
        }

        var config = _host.Services.GetRequiredService<ConsoleConfigService>();
        var theme = config.Current.UseDarkTheme ? ApplicationTheme.Dark : ApplicationTheme.Light;
        ApplicationThemeManager.Apply(theme);
        ApplicationAccentColorManager.Apply(Color.FromRgb(88, 101, 242), theme);
        await _host.StartAsync();

        if (e.Args.Contains("--smoke-ui", StringComparer.OrdinalIgnoreCase))
        {
            var shotDir = e.Args.SkipWhile(a => !string.Equals(a, "--shot-dir", StringComparison.OrdinalIgnoreCase)).Skip(1).FirstOrDefault();
            var verifyChild = e.Args.Contains("--verify-child", StringComparer.OrdinalIgnoreCase);
            var control = _host.Services.GetRequiredService<ControlApiClient>();

            if (verifyChild)
            {
                for (var i = 0; i < 60; i++)
                {
                    var st = await control.GetStatusAsync();
                    if (st.Ok && st.Data?.AllReady == true) break;
                    await Task.Delay(500);
                }
            }
            else
            {
                await Task.Delay(1200);
            }

            var nav = _host.Services.GetRequiredService<INavigationService>();
            var win = _host.Services.GetRequiredService<INavigationWindow>() as Window;

            void Capture(string name)
            {
                if (string.IsNullOrWhiteSpace(shotDir) || win is null) return;
                Directory.CreateDirectory(shotDir);
                var dpi = System.Windows.Media.VisualTreeHelper.GetDpi(win);
                var w = (int)Math.Ceiling(win.ActualWidth * dpi.DpiScaleX);
                var h = (int)Math.Ceiling(win.ActualHeight * dpi.DpiScaleY);
                if (w <= 0 || h <= 0) return;
                var rtb = new System.Windows.Media.Imaging.RenderTargetBitmap(w, h, dpi.PixelsPerInchX, dpi.PixelsPerInchY, System.Windows.Media.PixelFormats.Pbgra32);
                rtb.Render(win);
                var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
                encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(rtb));
                using var fs = File.Create(Path.Combine(shotDir, $"{name}.png"));
                encoder.Save(fs);
            }

            Capture("01-office-start");
            var officeVm = _host.Services.GetRequiredService<OfficeViewModel>();
            officeVm.OpenMemberDetailCommand.Execute(null);
            await Task.Delay(500);
            Capture("02-member-detail");
            nav.Navigate(typeof(MemoryPage));
            await Task.Delay(800);
            Capture("03-memory");
            nav.Navigate(typeof(LogsPage));
            await Task.Delay(900);
            Capture("04-terminal-logs");
            nav.Navigate(typeof(SettingsPage));
            await Task.Delay(600);
            Capture("05-settings");
            if (win is MainWindow mw)
            {
                await mw.ForceExitAsync();
            }
            else
            {
                Shutdown(0);
            }
        }
    }

    private static async Task<int> RunReadOnlyApiSmokeAsync()
    {
        var config = _host.Services.GetRequiredService<ConsoleConfigService>();
        var control = _host.Services.GetRequiredService<ControlApiClient>();
        var office = _host.Services.GetRequiredService<OfficeApiClient>();
        var memory = _host.Services.GetRequiredService<MemoryApiClient>();

        var report = new List<string>
        {
            $"Profile: {config.Current.Preset} ({config.Current.ControlPort}/{config.Current.OfficePort}/{config.Current.MemoryPort})"
        };

        var health = await control.ProbeHealthAsync();
        var status = await control.GetStatusAsync();
        var agents = await control.GetAgentsAsync();
        var bindings = await control.GetBindingsAsync();
        var logs = await control.GetLogsAsync(0, limit: 5);

        var members = await office.GetMembersAsync();
        var messages = await office.ReadMessagesAsync(limit: 5);
        var tasks = await office.ListTasksAsync();
        var alerts = await office.ReadAlertsAsync();

        var cats = await memory.ListCategoriesAsync("memory");
        var catalog = await memory.PreviewCatalogAsync(full: false);
        var maintenance = await memory.ListMaintenanceTasksAsync();

        report.Add($"control/health: {(health is not null ? $"ok instance={health.InstanceId}" : "FAIL")}");
        report.Add($"control/status: {(status.Ok ? $"ok allReady={status.Data?.AllReady} office={status.Data?.Services.Office.Phase} memory={status.Data?.Services.Memory.Phase}" : $"FAIL {status.Error}")}");
        report.Add($"control/agents: {(agents.Ok ? $"ok count={agents.Data?.Agents.Count}" : $"FAIL {agents.Error}")}");
        report.Add($"control/bindings: {(bindings.Ok ? $"ok count={bindings.Data?.Bindings.Count}" : $"FAIL {bindings.Error}")}");
        report.Add($"control/logs: {(logs.Ok ? $"ok lines={logs.Data?.Lines.Count} lastSeq={logs.Data?.LastSeq}" : $"FAIL {logs.Error}")}");
        report.Add($"office/get_members: {(members.Ok ? $"ok count={members.Data?.Members.Count}" : $"FAIL {members.Error}")}");
        report.Add($"office/read_messages: {(messages.Ok ? $"ok count={messages.Data?.Count} fetched={messages.Data?.Messages.Count}" : $"FAIL {messages.Error}")}");
        report.Add($"office/list_tasks: {(tasks.Ok ? $"ok count={tasks.Data?.Count}" : $"FAIL {tasks.Error}")}");
        report.Add($"office/read_alerts: {(alerts.Ok ? $"ok count={alerts.Data?.Count}" : $"FAIL {alerts.Error}")}");
        report.Add($"memory/list_categories: {(cats.Ok ? $"ok count={cats.Data?.Categories.Count}" : $"FAIL {cats.Error}")}");
        report.Add($"memory/catalog(write=false): {(catalog.Ok ? $"ok memory={catalog.Data?.Memory?.Count} handover={catalog.Data?.Handover?.Count}" : $"FAIL {catalog.Error}")}");
        report.Add($"memory/tasks: {(maintenance.Ok ? $"ok count={maintenance.Data?.Tasks.Count}" : $"FAIL {maintenance.Error}")}");

        var outPath = Path.Combine(AppContext.BaseDirectory, "smoke-api-report.txt");
        await File.WriteAllLinesAsync(outPath, report);

        var allOk = health is not null && status.Ok && agents.Ok && bindings.Ok && logs.Ok &&
                    members.Ok && messages.Ok && tasks.Ok && alerts.Ok && cats.Ok && catalog.Ok && maintenance.Ok;
        return allOk ? 0 : 1;
    }

    private static async Task<int> RunIsolatedWriteSmokeAsync()
    {
        var tempRoot = Path.Combine(Path.GetTempPath(), $"uc-write-smoke-{Guid.NewGuid():N}");
        Directory.CreateDirectory(tempRoot);

        var config = _host.Services.GetRequiredService<ConsoleConfigService>();
        var originalProfile = config.Current.Clone();
        var isoProfile = new Models.ConsoleProfile
        {
            Preset = Models.EnvironmentPreset.Custom,
            ControlPort = 39395,
            OfficePort = 37887,
            MemoryPort = 39391,
            RepoRoot = originalProfile.RepoRoot,
            DataRoot = tempRoot,
            NodeExecutable = originalProfile.NodeExecutable,
            UseDarkTheme = true,
            UseMockFallbackWhenOffline = false
        };
        config.UpdateProfile(isoProfile);

        var processHost = _host.Services.GetRequiredService<BackendProcessHost>();
        var control = _host.Services.GetRequiredService<ControlApiClient>();
        var office = _host.Services.GetRequiredService<OfficeApiClient>();
        var memory = _host.Services.GetRequiredService<MemoryApiClient>();
        var report = new List<string>();
        var allPass = true;

        void Check(string name, bool ok, string detail = "")
        {
            report.Add($"{name}: {(ok ? "PASS" : "FAIL")} {detail}".Trim());
            if (!ok) allPass = false;
        }

        try
        {
            await processHost.StartAsChildProcessAsync();
            var ready = false;
            for (var i = 0; i < 60; i++)
            {
                var st = await control.GetStatusAsync();
                if (st.Ok && st.Data?.AllReady == true)
                {
                    ready = true;
                    break;
                }
                await Task.Delay(500);
            }
            Check("isolated/startup", ready);

            using var rawHttp = new HttpClient(new HttpClientHandler { UseProxy = false });
            using var jsonContent1 = new StringContent(
                "{\"id\":\"smoke-fish\",\"nick\":\"冒烟鱼\",\"model\":\"test\"}",
                System.Text.Encoding.UTF8, "application/json");
            var regResp = await rawHttp.PostAsync($"{isoProfile.ControlBaseUrl}/agents", jsonContent1);
            Check("control/post-agents", regResp.IsSuccessStatusCode);

            using var sessContent1 = new StringContent(
                "{\"agentId\":\"smoke-fish\",\"sessionId\":\"sess-w1\",\"workspace\":\"C:\\\\workspace\",\"host\":\"127.0.0.1:50001\"}",
                System.Text.Encoding.UTF8, "application/json");
            var s1 = await rawHttp.PostAsync($"{isoProfile.ControlBaseUrl}/sessions", sessContent1);
            using var sessContent2 = new StringContent(
                "{\"agentId\":\"smoke-fish\",\"sessionId\":\"sess-w2\",\"workspace\":\"C:\\\\workspace\",\"host\":\"127.0.0.1:50001\"}",
                System.Text.Encoding.UTF8, "application/json");
            var s2 = await rawHttp.PostAsync($"{isoProfile.ControlBaseUrl}/sessions", sessContent2);
            Check("control/post-sessions", s1.IsSuccessStatusCode && s2.IsSuccessStatusCode);

            var b1 = await control.BindSessionAsync("smoke-fish", "office", "sess-w1", @"C:\workspace", "127.0.0.1:50001", null);
            Check("control/bind-v1", b1.Ok && b1.Data?.Binding?.Host == "127.0.0.1:50001", $"host={b1.Data?.Binding?.Host}");

            var b2 = await control.BindSessionAsync("smoke-fish", "office", "sess-w2", @"C:\workspace", "127.0.0.1:50001", b1.Data?.Binding?.Version);
            Check("control/rebind-keep-host", b2.Ok && b2.Data?.Binding?.Version == 2 && b2.Data?.Binding?.Host == "127.0.0.1:50001", $"v={b2.Data?.Binding?.Version} host={b2.Data?.Binding?.Host}");

            var bConflict = await control.BindSessionAsync("smoke-fish", "office", "sess-w1", @"C:\workspace", "127.0.0.1:50001", 1);
            Check("control/rebind-409", !bConflict.Ok && bConflict.StatusCode == 409 && bConflict.ConflictBody?.Current?.Version == 2);

            var unbind = await control.UnbindSessionAsync("smoke-fish", "office", 2);
            Check("control/unbind", unbind.Ok && unbind.Data?.Cleared == true);

            // Chat message carries yyyyMMddHHmmss time and is filterable by today's date
            var today = DateTime.Now.ToString("yyyyMMdd");
            var chatRes = await office.SendChatMessageAsync(["smoke-fish"], "smoke-chat-with-time");
            var msgsToday = await office.ReadMessagesAsync(50, date: today);
            var foundChat = msgsToday.Ok && msgsToday.Data?.Messages.Any(m => m.Time?.StartsWith(today) == true) == true;
            Check("office/chat-with-time", chatRes.Ok && foundChat, $"todayCount={msgsToday.Data?.Count}");

            // Bring smoke-fish online via register + presence so task.assign passes status.canAssign
            using var sseClient = new HttpClient(new HttpClientHandler { UseProxy = false }) { Timeout = Timeout.InfiniteTimeSpan };
            using var sseStream = await sseClient.GetStreamAsync($"{isoProfile.OfficeBaseUrl}/api/alive?memberId=smoke-fish");
            var tokenFile = Path.Combine(tempRoot, "control", "internal.token");
            var internalTok = File.Exists(tokenFile) ? File.ReadAllText(tokenFile).Trim() : string.Empty;

            using var regOfficeReq = new HttpRequestMessage(HttpMethod.Post, $"{isoProfile.OfficeBaseUrl}/api/call")
            {
                Content = new StringContent(
                    "{\"memberId\":\"smoke-fish\",\"tool\":\"register\",\"args\":{\"memberId\":\"smoke-fish\",\"nick\":\"冒烟鱼\",\"model\":\"test\"}}",
                    System.Text.Encoding.UTF8, "application/json")
            };
            regOfficeReq.Headers.TryAddWithoutValidation("x-console-internal", internalTok);
            await rawHttp.SendAsync(regOfficeReq);

            using var presenceReq = new HttpRequestMessage(HttpMethod.Post, $"{isoProfile.OfficeBaseUrl}/api/call")
            {
                Content = new StringContent(
                    "{\"memberId\":\"smoke-fish\",\"tool\":\"presence\",\"args\":{\"memberId\":\"smoke-fish\",\"presence\":\"online\"}}",
                    System.Text.Encoding.UTF8, "application/json")
            };
            presenceReq.Headers.TryAddWithoutValidation("x-console-internal", internalTok);
            await rawHttp.SendAsync(presenceReq);

            var taskAssignRes = await office.SendTaskAssignAsync("烟雾派发测试", "smoke-fish", "验证 data.task 与 timeout", 25);
            var tasksList = await office.ListTasksAsync();
            Check("office/task-assign", taskAssignRes.Ok && tasksList.Ok && tasksList.Data?.Count == 1, taskAssignRes.Error ?? $"tasks={tasksList.Data?.Count}");

            var openAcct = await memory.OpenAccountPermanentLayerAsync("smoke-fish", tempRoot);
            var bStats = await memory.GetAgentBucketStatsAsync("smoke-fish");
            var bInject = await memory.GetAgentBucketInjectAsync("smoke-fish");
            var bList = await memory.GetAgentBucketListAsync("smoke-fish");
            Check("memory/bucket-real", openAcct.Ok && bStats.Ok && bInject.Ok && bList.Ok, openAcct.Error ?? $"active={bStats.Data?.Active}");
        }
        catch (Exception ex)
        {
            Check("exception", false, ex.Message);
        }
        finally
        {
            await processHost.ShutdownOnWindowCloseAsync();
            config.UpdateProfile(originalProfile);
            try { Directory.Delete(tempRoot, true); } catch { }
        }

        var outPath = Path.Combine(AppContext.BaseDirectory, "smoke-write-report.txt");
        await File.WriteAllLinesAsync(outPath, report);
        return allPass ? 0 : 1;
    }

    private async void OnExit(object sender, ExitEventArgs e)
    {
        try
        {
            var hostProc = _host.Services.GetService<BackendProcessHost>();
            if (hostProc is not null)
            {
                await hostProc.ShutdownOnWindowCloseAsync();
            }
        }
        catch
        {
            // Ignore shutdown errors
        }
        await _host.StopAsync();
        _host.Dispose();
    }

    private void OnDispatcherUnhandledException(object sender, DispatcherUnhandledExceptionEventArgs e)
    {
        try
        {
            var logDir = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), "UnifiedConsole");
            Directory.CreateDirectory(logDir);
            File.AppendAllText(Path.Combine(logDir, "ui-errors.log"), $"[{DateTime.Now:O}] {e.Exception}\n");
        }
        catch
        {
            // Ignore logging error
        }
        e.Handled = true;
    }
}
