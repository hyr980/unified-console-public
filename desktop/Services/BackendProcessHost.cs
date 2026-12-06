using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using UnifiedConsole.Desktop.Models;

namespace UnifiedConsole.Desktop.Services;

/// <summary>
/// Owns the local Node backend supervisor as a direct child process of the desktop UI.
/// Streams stdout/stderr into the embedded terminal view and tears down the child tree
/// cleanly when the desktop window closes.
/// </summary>
public sealed class BackendProcessHost : IDisposable
{
    private readonly ConsoleConfigService _config;
    private readonly ControlApiClient _control;
    private readonly object _sync = new();
    private readonly IntPtr _jobHandle;

    private Process? _supervisorProcess;
    private bool _disposed;

    public ObservableCollection<string> TerminalLines { get; } = [];
    public bool IsOwnedByDesktop { get; private set; }
    public int? OwnedSupervisorPid => _supervisorProcess is { HasExited: false } p ? p.Id : null;
    public string HostModeSummary { get; private set; } = "未启动";

    public event Action? TerminalAppended;
    public event Action? HostStateChanged;

    public BackendProcessHost(ConsoleConfigService config, ControlApiClient control)
    {
        _config = config;
        _control = control;
        _jobHandle = CreateKillOnCloseJob();
    }

    public async Task InitializeOnUiLaunchAsync()
    {
        AppendLine($"[桌面托管] 正在检查控制面端口 {_config.Current.ControlPort} ...");
        var existing = await _control.ProbeHealthAsync();
        if (existing is not null)
        {
            IsOwnedByDesktop = false;
            HostModeSummary = $"已连接外部托管实例 {existing.InstanceId}（非本窗口子进程）";
            AppendLine($"[桌面托管] 检测到外部已有控制面实例在运行（{existing.InstanceId}），已直接接入。");
            if (!existing.AllReady)
            {
                AppendLine("[桌面托管] 外部托管处于未就绪/停止态，自动发送 POST /ensure 拉起两路后端...");
                await _control.EnsureAsync();
            }
            RaiseStateChanged();
            return;
        }

        await StartAsChildProcessAsync();
    }

    public async Task StartAsChildProcessAsync()
    {
        var profile = _config.Current;
        var entry = Path.Combine(profile.RepoRoot, "supervisor", "index.mjs");
        if (!File.Exists(entry))
        {
            HostModeSummary = "未找到 supervisor/index.mjs";
            AppendLine($"[错误] 找不到控制面入口：{entry}");
            RaiseStateChanged();
            return;
        }

        // If we already have a running child, just ensure backends are up.
        if (_supervisorProcess is { HasExited: false })
        {
            AppendLine("[桌面托管] 子进程已在运行，发送 POST /ensure 确保两路后端就绪...");
            var res = await _control.EnsureAsync();
            AppendLine(res.Ok
                ? $"[桌面托管] ensure 完成：office={res.Data?.Services.Office.Phase}, memory={res.Data?.Services.Memory.Phase}"
                : $"[错误] ensure 失败：{res.Error}");
            RaiseStateChanged();
            return;
        }

        var existing = await _control.ProbeHealthAsync();
        if (existing is not null)
        {
            IsOwnedByDesktop = false;
            HostModeSummary = $"已连接外部托管实例 {existing.InstanceId}";
            AppendLine($"[桌面托管] 控制面端口已有实例（{existing.InstanceId}），发送 /ensure ...");
            await _control.EnsureAsync();
            RaiseStateChanged();
            return;
        }

        var dataRoot = profile.EffectiveDataRoot;
        Directory.CreateDirectory(Path.Combine(dataRoot, "control", "logs"));

        var nodeExe = string.IsNullOrWhiteSpace(profile.NodeExecutable) ? "node" : profile.NodeExecutable;
        var psi = new ProcessStartInfo
        {
            FileName = nodeExe,
            Arguments = $"\"{entry}\"",
            WorkingDirectory = profile.RepoRoot,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            RedirectStandardInput = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8
        };

        psi.Environment["CONSOLE_DATA_ROOT"] = dataRoot;
        psi.Environment["CONSOLE_PORT"] = profile.ControlPort.ToString();
        psi.Environment["OFFICE_PORT"] = profile.OfficePort.ToString();
        psi.Environment["MEM3_PORT"] = profile.MemoryPort.ToString();
        psi.Environment["BILI_PORT"] = profile.BiliPort.ToString();
        psi.Environment["DOUYIN_PORT"] = profile.DouyinPort.ToString();
        if (!string.IsNullOrWhiteSpace(profile.OfficeUiToken))
        {
            psi.Environment["OFFICE_UI_TOKEN"] = profile.OfficeUiToken;
        }

        try
        {
            var proc = new Process { StartInfo = psi, EnableRaisingEvents = true };
            proc.OutputDataReceived += (_, e) =>
            {
                if (e.Data is not null) AppendLine(e.Data);
            };
            proc.ErrorDataReceived += (_, e) =>
            {
                if (e.Data is not null) AppendLine($"[ERR] {e.Data}");
            };
            proc.Exited += (_, _) =>
            {
                AppendLine($"[桌面托管] 托管子进程已退出（ExitCode={proc.ExitCode}）");
                IsOwnedByDesktop = false;
                HostModeSummary = "已停止";
                RaiseStateChanged();
            };

            if (!proc.Start())
            {
                AppendLine("[错误] 无法启动 node supervisor/index.mjs");
                return;
            }

            AssignProcessToJob(_jobHandle, proc);
            proc.BeginOutputReadLine();
            proc.BeginErrorReadLine();

            _supervisorProcess = proc;
            IsOwnedByDesktop = true;
            HostModeSummary = $"前端子进程托管中（PID={proc.Id}，关窗口自动停止）";
            AppendLine($"[桌面托管] 已拉起后端托管子进程 PID={proc.Id}（端口 {profile.ControlPort} / {profile.OfficePort} / {profile.MemoryPort}）");
            RaiseStateChanged();
        }
        catch (Exception ex)
        {
            HostModeSummary = "启动失败";
            AppendLine($"[错误] 拉起子进程异常：{ex.Message}");
            RaiseStateChanged();
            return;
        }

        // Wait briefly for /health to come online
        for (var i = 0; i < 40; i++)
        {
            await Task.Delay(350);
            var h = await _control.ProbeHealthAsync();
            if (h is not null)
            {
                AppendLine($"[桌面托管] 控制面已应答 /health（instanceId={h.InstanceId}）");
                RaiseStateChanged();
                return;
            }
        }
    }

    public async Task StopBackendAsync()
    {
        AppendLine("[桌面托管] 正在停止后端服务...");
        await _control.StopAllAsync();
        await KillOwnedSupervisorAsync();
        RaiseStateChanged();
    }

    public async Task RestartAsOwnedChildAsync()
    {
        await StopBackendAsync();
        await Task.Delay(400);
        await StartAsChildProcessAsync();
    }

    public async Task RunShellCommandAsync(string commandText)
    {
        var cmd = commandText.Trim();
        if (string.IsNullOrWhiteSpace(cmd)) return;

        AppendLine($"> {cmd}");
        var psi = new ProcessStartInfo
        {
            FileName = "pwsh.exe",
            Arguments = $"-NoLogo -NoProfile -Command \"{cmd.Replace("\"", "\\\"")}\"",
            WorkingDirectory = _config.Current.RepoRoot,
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
            RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8,
            StandardErrorEncoding = Encoding.UTF8
        };

        // Fallback to powershell.exe if pwsh.exe is absent
        try
        {
            using var proc = new Process { StartInfo = psi };
            proc.OutputDataReceived += (_, e) => { if (e.Data is not null) AppendLine(e.Data); };
            proc.ErrorDataReceived += (_, e) => { if (e.Data is not null) AppendLine($"[ERR] {e.Data}"); };
            proc.Start();
            proc.BeginOutputReadLine();
            proc.BeginErrorReadLine();
            await proc.WaitForExitAsync();
            AppendLine($"[命令完成] ExitCode={proc.ExitCode}");
        }
        catch (Win32Exception)
        {
            psi.FileName = "powershell.exe";
            using var proc = new Process { StartInfo = psi };
            proc.OutputDataReceived += (_, e) => { if (e.Data is not null) AppendLine(e.Data); };
            proc.ErrorDataReceived += (_, e) => { if (e.Data is not null) AppendLine($"[ERR] {e.Data}"); };
            proc.Start();
            proc.BeginOutputReadLine();
            proc.BeginErrorReadLine();
            await proc.WaitForExitAsync();
            AppendLine($"[命令完成] ExitCode={proc.ExitCode}");
        }
        catch (Exception ex)
        {
            AppendLine($"[命令失败] {ex.Message}");
        }
    }

    public async Task ShutdownOnWindowCloseAsync()
    {
        if (_supervisorProcess is { HasExited: false })
        {
            try
            {
                using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(2));
                await _control.StopAllAsync(cts.Token);
            }
            catch
            {
                // Ignore timeout during window shutdown
            }
        }
        await KillOwnedSupervisorAsync();
    }

    private Task KillOwnedSupervisorAsync()
    {
        var proc = _supervisorProcess;
        _supervisorProcess = null;
        IsOwnedByDesktop = false;
        HostModeSummary = "已停止";

        if (proc is not null)
        {
            try
            {
                if (!proc.HasExited)
                {
                    proc.Kill(entireProcessTree: true);
                }
            }
            catch
            {
                // Ignore if already exited
            }
            finally
            {
                proc.Dispose();
            }
        }
        return Task.CompletedTask;
    }

    private void AppendLine(string line)
    {
        var stamped = $"[{DateTime.Now:HH:mm:ss}] {line}";
        var disp = Application.Current?.Dispatcher;
        if (disp is null || disp.CheckAccess())
        {
            PushLine(stamped);
        }
        else
        {
            disp.BeginInvoke(() => PushLine(stamped));
        }
    }

    private void PushLine(string line)
    {
        lock (_sync)
        {
            TerminalLines.Add(line);
            while (TerminalLines.Count > 1500)
            {
                TerminalLines.RemoveAt(0);
            }
        }
        TerminalAppended?.Invoke();
    }

    private void RaiseStateChanged()
    {
        var disp = Application.Current?.Dispatcher;
        if (disp is null || disp.CheckAccess())
        {
            HostStateChanged?.Invoke();
        }
        else
        {
            disp.BeginInvoke(() => HostStateChanged?.Invoke());
        }
    }

    public void Dispose()
    {
        if (_disposed) return;
        _disposed = true;
        _supervisorProcess?.Dispose();
        if (_jobHandle != IntPtr.Zero)
        {
            CloseHandle(_jobHandle);
        }
    }

    // ── Win32 Job Object (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE) guarantees zero orphan backend processes ──

    private static IntPtr CreateKillOnCloseJob()
    {
        var job = CreateJobObject(IntPtr.Zero, null);
        if (job == IntPtr.Zero) return IntPtr.Zero;

        var info = new JOBOBJECT_EXTENDED_LIMIT_INFORMATION
        {
            BasicLimitInformation = new JOBOBJECT_BASIC_LIMIT_INFORMATION
            {
                LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_CLOSE
            }
        };
        var length = Marshal.SizeOf<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>();
        var ptr = Marshal.AllocHGlobal(length);
        try
        {
            Marshal.StructureToPtr(info, ptr, false);
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, ptr, (uint)length);
        }
        finally
        {
            Marshal.FreeHGlobal(ptr);
        }
        return job;
    }

    private static void AssignProcessToJob(IntPtr job, Process proc)
    {
        if (job == IntPtr.Zero) return;
        try
        {
            AssignProcessToJobObject(job, proc.Handle);
        }
        catch
        {
            // Ignore if already in an incompatible nested job
        }
    }

    private const int JobObjectExtendedLimitInformation = 9;
    private const uint JOB_OBJECT_LIMIT_KILL_ON_CLOSE = 0x2000;

    [DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr CreateJobObject(IntPtr lpJobAttributes, string? lpName);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool SetInformationJobObject(IntPtr hJob, int infoClass, IntPtr lpInfo, uint cbInfoLength);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool AssignProcessToJobObject(IntPtr hJob, IntPtr hProcess);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr hObject);

    [StructLayout(LayoutKind.Sequential)]
    private struct JOBOBJECT_BASIC_LIMIT_INFORMATION
    {
        public long PerProcessUserTimeLimit;
        public long PerJobUserTimeLimit;
        public uint LimitFlags;
        public UIntPtr MinimumWorkingSetSize;
        public UIntPtr MaximumWorkingSetSize;
        public uint ActiveProcessLimit;
        public UIntPtr Affinity;
        public uint PriorityClass;
        public uint SchedulingClass;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct IO_COUNTERS
    {
        public ulong ReadOperationCount;
        public ulong WriteOperationCount;
        public ulong OtherOperationCount;
        public ulong ReadTransferCount;
        public ulong WriteTransferCount;
        public ulong OtherTransferCount;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct JOBOBJECT_EXTENDED_LIMIT_INFORMATION
    {
        public JOBOBJECT_BASIC_LIMIT_INFORMATION BasicLimitInformation;
        public IO_COUNTERS IoInfo;
        public UIntPtr ProcessMemoryLimit;
        public UIntPtr JobMemoryLimit;
        public UIntPtr PeakProcessMemoryUsed;
        public UIntPtr PeakJobMemoryUsed;
    }
}
