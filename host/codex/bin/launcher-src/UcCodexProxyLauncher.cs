// uc-codex-proxy-launcher.exe — UC Codex app-server 转发器的 Windows 可执行启动器（.NET Framework 4.x, C# 5）。
//
// 为什么需要它：
//   Codex 桌面支持用环境变量 CODEX_CLI_PATH 覆盖 app-server 的可执行文件，但它是直接
//   CreateProcess/spawn 这个文件 —— Node 的 spawn('.cmd') 会报 EINVAL，所以必须是一个
//   **真正的 PE 可执行文件**。这个小 exe 只做一件事：把自己收到的全部参数原样交给
//   node，由 node 跑 host/codex/app-server-proxy.mjs（真正的 stdio 转发器）。
//
// 用法（桌面启动环境）：
//   CODEX_CLI_PATH = <本 exe 的绝对路径>
//   UC_CODEX_REAL_EXE = <真正的 codex.exe 绝对路径>           （必需；桌面原本用的那个）
//   UC_CODEX_PROXY_STATE_DIR = <放 app-server-proxy.json 的目录>（可选；默认 CODEX_HOME/unified-console-state）
//   UC_CODEX_NODE = <node.exe 绝对路径>                         （可选；默认按 PATH 找 node）
//   UC_CODEX_PROXY_NODE = <app-server-proxy.mjs 绝对路径>       （可选；默认按 exe 同目录/仓库相对位置找）
//
// 行为：
//   1. 只对第一个参数（以及跳过 -c/--config 这类带值选项后的）真正子命令是 `app-server` 时才走转发器；
//      其他子命令（--version、exec、queue …）**原样短路**直连真正的 codex.exe（继承同一份 stdin/stdout/stderr、退出码一致）。
//   2. `app-server ...`：用 node 跑 app-server-proxy.mjs --real <真 exe> --state-dir <dir> -- <原始全部参数>。
//      父进程标准句柄直接继承给 node，**不经过本 exe 缓冲/改写**：stdio 字节完全透传。
//   3. 本 exe 等待 node 退出后以同样退出码退出；stdin 关闭时 node 侧会自行结束并带走真 app-server。
//   4. 所有诊断写 stderr（不污染 stdout 的 JSON-RPC）。

using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Text;
using System.Threading;

static class Program
{
    static int Main(string[] args)
    {
        try
        {
            return Run(args);
        }
        catch (Exception ex)
        {
            try { Console.Error.WriteLine("[uc-codex-proxy-launcher] failed to start: " + ex.Message); } catch { }
            return 1;
        }
    }

    static int Run(string[] args)
    {
#if UC_DESKTOP
        // Installed launcher only. Follow the active Store package across upgrades.
        string dir = AppDomain.CurrentDomain.BaseDirectory;
        string realExe = null;
        foreach (var proc in Process.GetProcessesByName("ChatGPT"))
        {
            using (proc) try
            {
                string app = proc.MainModule.FileName;
                if (app.IndexOf(@"\WindowsApps\OpenAI.Codex_", StringComparison.OrdinalIgnoreCase) < 0) continue;
                string bundled = Path.Combine(Path.GetDirectoryName(app), "resources", "codex.exe");
                if (File.Exists(bundled)) { realExe = bundled; break; }
            } catch (System.ComponentModel.Win32Exception) {} catch (InvalidOperationException) {}
        }
        if (realExe == null)
        {
            string cache = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.LocalApplicationData), @"OpenAI\Codex\bin");
            if (Directory.Exists(cache))
                foreach (string d in Directory.GetDirectories(cache))
                {
                    string cli = Path.Combine(d, "codex.exe");
                    if (File.Exists(cli) && (realExe == null || File.GetLastWriteTimeUtc(cli) > File.GetLastWriteTimeUtc(realExe))) realExe = cli;
                }
        }
        if (realExe == null) throw new FileNotFoundException("Cannot locate Codex Desktop CLI");
        Environment.SetEnvironmentVariable("CODEX_CLI_PATH", null);
        Environment.SetEnvironmentVariable("UC_CODEX_PROXY_NODE", Path.Combine(dir, "app-server-proxy.mjs"));
        string node = File.ReadAllText(Path.Combine(dir, "node.txt")).Trim();
        if (!File.Exists(node) || !File.Exists(Path.Combine(dir, "app-server-proxy.mjs"))) return RunInherit(realExe, args);
        Environment.SetEnvironmentVariable("UC_CODEX_NODE", node);
#else
        string realExe = Environment.GetEnvironmentVariable("UC_CODEX_REAL_EXE");
        if (string.IsNullOrEmpty(realExe))
        {
            Console.Error.WriteLine("[uc-codex-proxy-launcher] missing env UC_CODEX_REAL_EXE (absolute path to the real codex.exe)");
            return 2;
        }
        if (!File.Exists(realExe))
        {
            Console.Error.WriteLine("[uc-codex-proxy-launcher] UC_CODEX_REAL_EXE file does not exist: " + realExe);
            return 2;
        }

#endif
        bool isAppServer = IsAppServerInvocation(args);
        if (!isAppServer)
        {
            // 原样短路给真正的 codex：同参数、同 stdio、等退出码。
            return RunInherit(realExe, args);
        }

        string proxyScript = ResolveProxyScript();
        if (proxyScript == null)
        {
            Console.Error.WriteLine("[uc-codex-proxy-launcher] cannot find app-server-proxy.mjs (set UC_CODEX_PROXY_NODE to its absolute path)");
            return 2;
        }
        string nodeErr = null;
        string nodeExe = ResolveNode(out nodeErr);
        if (nodeExe == null)
        {
            Console.Error.WriteLine("[uc-codex-proxy-launcher] " + (nodeErr ?? "cannot find node.exe (set UC_CODEX_NODE to its absolute path)"));
            return 2;
        }
        string stateDir = Environment.GetEnvironmentVariable("UC_CODEX_PROXY_STATE_DIR");
        if (string.IsNullOrEmpty(stateDir))
        {
            string codexHome = Environment.GetEnvironmentVariable("CODEX_HOME");
            if (string.IsNullOrEmpty(codexHome))
                codexHome = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), ".codex");
            stateDir = Path.Combine(codexHome, "unified-console-state");
        }

        var list = new List<string>();
        list.Add(proxyScript);
        list.Add("--real");
        list.Add(realExe);
        list.Add("--state-dir");
        list.Add(stateDir);
        list.Add("--");
        foreach (string a in args) list.Add(a);
        return RunInherit(nodeExe, list.ToArray());
    }

    /// <summary>
    /// 判断这次调用是否 `app-server` 子命令。
    /// 规则：跳过开头的全局选项（-c/--config 带值；-c=.../--key=value 形式；--enable/--disable 等带值；
    /// 其余以 - 开头的视为旗标），第一个非选项位置参数若是 "app-server" 则算 app-server 调用。
    /// </summary>
    static bool IsAppServerInvocation(string[] args)
    {
        int i = 0;
        while (i < args.Length)
        {
            string a = args[i];
            if (a == null) { i++; continue; }
            if (a == "--") { i++; break; }
            if (a.Length > 0 && a[0] == '-')
            {
                // 带值选项：跳过它的值（如果没用 = 形式连写）
                bool takesValue =
                    a == "-c" || a == "--config" || a == "--enable" || a == "--disable" ||
                    a == "--model" || a == "-m" || a == "--profile" || a == "-p" ||
                    a == "--startup-client-info" || a == "--cloud-skills-snapshot" || a == "--code-mode-host";
                if (takesValue && a.IndexOf('=') < 0) i += 2; else i += 1;
                continue;
            }
            break;
        }
        if (i >= args.Length) return false;
        return string.Equals(args[i], "app-server", StringComparison.OrdinalIgnoreCase);
    }

    static string ResolveProxyScript()
    {
        string env = Environment.GetEnvironmentVariable("UC_CODEX_PROXY_NODE");
        if (!string.IsNullOrEmpty(env))
        {
            // 显式指定了就以它为准（指错也不静默换别的脚本）。
            return File.Exists(env) ? env : null;
        }

        string exeDir = Path.GetDirectoryName(System.Reflection.Assembly.GetExecutingAssembly().Location);
        // 1) 启动器同目录（部署时把 app-server-proxy.mjs 与它放一起）
        string sameDir = Path.Combine(exeDir, "app-server-proxy.mjs");
        if (File.Exists(sameDir)) return sameDir;
        // 2) 仓库内开发布局：host/codex/ 下或 host/codex/bin/ 下都算
        string[] candidates = new string[]
        {
            Path.Combine(exeDir, "..", "app-server-proxy.mjs"),
            Path.Combine(exeDir, "..", "..", "host", "codex", "app-server-proxy.mjs"),
            Path.Combine(exeDir, "..", "..", "app-server-proxy.mjs"),
        };
        foreach (string c in candidates)
        {
            try { if (File.Exists(Path.GetFullPath(c))) return Path.GetFullPath(c); } catch { }
        }
        return null;
    }

    static string ResolveNode(out string err)
    {
        err = null;
        string env = Environment.GetEnvironmentVariable("UC_CODEX_NODE");
        if (!string.IsNullOrEmpty(env))
        {
            // 显式指定了就不静默回退：指错要明确报错，免得排查时以为用了指定的 node。
            if (File.Exists(env)) return env;
            err = "UC_CODEX_NODE 指向的文件不存在: " + env;
            return null;
        }
        // PATH 里找 node.exe
        string path = Environment.GetEnvironmentVariable("PATH") ?? "";
        foreach (string dir in path.Split(Path.PathSeparator))
        {
            if (string.IsNullOrEmpty(dir)) continue;
            try
            {
                string p = Path.Combine(dir.Trim(), "node.exe");
                if (File.Exists(p)) return p;
            }
            catch { }
        }
        // 常见位置兜底（不依赖 PATH 被桌面改动）
        string[] known = new string[]
        {
            @"D:\node22LTS\node.exe",
            Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ProgramFiles), "nodejs", "node.exe"),
        };
        foreach (string k in known) { if (File.Exists(k)) return k; }
        return null;
    }

    /// <summary>
    /// 启动子进程，把父进程的 stdin/stdout/stderr 与子进程之间做**字节级原样泵送**。
    /// 不用"继承句柄"：.NET 的 Process.Start 在未重定向时不一定把父进程的标准句柄传给子进程
    /// （实测 PowerShell 下启动器 --version 无输出）；显式重定向 + BaseStream 泵送才保真。
    /// </summary>
    static int RunInherit(string fileName, string[] args)
    {
        var psi = new ProcessStartInfo();
        psi.FileName = fileName;
        psi.UseShellExecute = false;
        psi.CreateNoWindow = true;
        psi.RedirectStandardInput = true;
        psi.RedirectStandardOutput = true;
        psi.RedirectStandardError = true;
        psi.Arguments = JoinArgs(args);
        Process p = new Process();
        p.StartInfo = psi;
        p.Start();

        Stream parentIn = Console.OpenStandardInput();
        Stream parentOut = Console.OpenStandardOutput();
        Stream parentErr = Console.OpenStandardError();
        Stream childIn = p.StandardInput.BaseStream;
        Stream childOut = p.StandardOutput.BaseStream;
        Stream childErr = p.StandardError.BaseStream;

        Thread tIn = new Thread(delegate() { Pump(parentIn, childIn, true); });
        Thread tOut = new Thread(delegate() { Pump(childOut, parentOut, false); });
        Thread tErr = new Thread(delegate() { Pump(childErr, parentErr, false); });
        tIn.IsBackground = true; tOut.IsBackground = true; tErr.IsBackground = true;
        tOut.Start(); tErr.Start(); tIn.Start();

        p.WaitForExit();
        try { tOut.Join(3000); } catch { }
        try { tErr.Join(3000); } catch { }
        try { childIn.Close(); } catch { }
        try { return p.ExitCode; } catch { return 0; }
    }

    /// <summary>字节原样泵送（不流转码、不改换行）；closeDstAtEnd=true 时读完即关对端（给子进程送 EOF）。</summary>
    static void Pump(Stream src, Stream dst, bool closeDstAtEnd)
    {
        try
        {
            byte[] buf = new byte[65536];
            int n;
            while ((n = src.Read(buf, 0, buf.Length)) > 0)
            {
                dst.Write(buf, 0, n);
                dst.Flush();
            }
        }
        catch { }
        try { if (closeDstAtEnd) dst.Close(); } catch { }
    }

    /// <summary>Windows 命令行参数拼接：需要时空格/引号/反斜杠正确转义。</summary>
    static string JoinArgs(string[] args)
    {
        var sb = new StringBuilder();
        foreach (string a in args)
        {
            if (sb.Length > 0) sb.Append(' ');
            sb.Append(Quote(a));
        }
        return sb.ToString();
    }

    static string Quote(string a)
    {
        if (a == null) a = "";
        // 不需要引号：非空且不含空白/制表符/引号
        bool need = a.Length == 0;
        if (!need)
        {
            foreach (char ch in a) { if (ch == ' ' || ch == '\t' || ch == '"') { need = true; break; } }
        }
        if (!need) return a;
        var sb = new StringBuilder();
        sb.Append('"');
        int backslashes = 0;
        foreach (char ch in a)
        {
            if (ch == '\\') { backslashes++; continue; }
            if (ch == '"')
            {
                // 引号前的反斜杠要翻倍，再转义引号
                sb.Append('\\', backslashes * 2 + 1);
                sb.Append('"');
                backslashes = 0;
                continue;
            }
            if (backslashes > 0) { sb.Append('\\', backslashes); backslashes = 0; }
            sb.Append(ch);
        }
        if (backslashes > 0) sb.Append('\\', backslashes * 2); // 结尾反斜杠要翻倍，避免转义收尾引号
        sb.Append('"');
        return sb.ToString();
    }
}
