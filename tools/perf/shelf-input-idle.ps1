param(
    [string]$Agent = "target/release/cloudwind.exe",
    [int]$Runs = 3,
    [int]$Seconds = 10,
    [switch]$InputTrace
)

$ErrorActionPreference = "Stop"
$Agent = (Resolve-Path -LiteralPath $Agent).Path

Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class ShelfPerfDesktop {
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct StartupInfo {
        public int Size;
        public string Reserved, Desktop, Title;
        public int X, Y, Width, Height, Columns, Rows, Fill, Flags;
        public short Show, ReservedSize;
        public IntPtr ReservedPointer, Input, Output, Error;
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo {
        public IntPtr Process, Thread;
        public int Pid, Tid;
    }

    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern IntPtr CreateDesktop(string name, IntPtr device, IntPtr devmode,
        int flags, int access, IntPtr security);
    [DllImport("user32.dll")]
    public static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(string application, StringBuilder command,
        IntPtr processSecurity, IntPtr threadSecurity, bool inheritHandles, uint flags,
        IntPtr environment, IntPtr directory, ref StartupInfo startup, out ProcessInfo info);
    [DllImport("kernel32.dll")]
    private static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll")]
    private static extern IntPtr OpenThread(uint access, bool inherit, uint tid);
    [DllImport("kernel32.dll")]
    private static extern int GetThreadDescription(IntPtr thread, out IntPtr description);
    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr memory);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool SetThreadDesktop(IntPtr desktop);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    private static extern IntPtr FindWindowEx(IntPtr parent, IntPtr after, string cls, string title);
    [DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out int pid);
    [DllImport("user32.dll", SetLastError = true)]
    private static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wparam, IntPtr lparam);
    [DllImport("user32.dll")]
    private static extern bool IsWindowVisible(IntPtr hwnd);

    public static string ThreadName(uint tid) {
        var thread = OpenThread(0x0800, false, tid);
        if (thread == IntPtr.Zero) return null;
        try {
            IntPtr description;
            if (GetThreadDescription(thread, out description) < 0) return null;
            try { return Marshal.PtrToStringUni(description); }
            finally { LocalFree(description); }
        } finally { CloseHandle(thread); }
    }

    private static IntPtr FindOwnedWindow(IntPtr parent, string cls, int pid, IntPtr skip) {
        IntPtr window = IntPtr.Zero;
        while ((window = FindWindowEx(parent, window, cls, null)) != IntPtr.Zero) {
            int owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner == pid && window != skip) break;
        }
        return window;
    }

    private static long Send(IntPtr hwnd, uint msg, int wp, int lp) {
        long qpc = Stopwatch.GetTimestamp();
        if (!PostMessage(hwnd, msg, new IntPtr(wp), new IntPtr(lp))) throw new Win32Exception();
        return qpc;
    }

    public static long[] Probe(IntPtr desktop, int pid) {
        var stamps = new long[4];
        Exception error = null;
        var probe = new Thread(() => {
            try {
                if (!SetThreadDesktop(desktop)) throw new Win32Exception();
                var messages = new IntPtr(-3);
                var hotkey = FindOwnedWindow(messages, "Static", pid, IntPtr.Zero);
                if (hotkey == IntPtr.Zero) throw new InvalidOperationException("Shelf hotkey HWND missing");
                // WM_HOTKEY goes only to this agent's registration on the private desktop.
                stamps[0] = Send(hotkey, 0x0312, 1, (0x87 << 16) | 7);
                var wait = Stopwatch.StartNew();
                IntPtr shelf;
                do {
                    shelf = FindOwnedWindow(IntPtr.Zero, "CloudwindShelfWindowClass", pid, IntPtr.Zero);
                    if (shelf != IntPtr.Zero && IsWindowVisible(shelf)) break;
                    Thread.Sleep(10);
                    if (wait.ElapsedMilliseconds > 5000)
                        throw new InvalidOperationException("Shelf never became visible");
                } while (true);
                Thread.Sleep(500);
                var searchHotkey = FindOwnedWindow(messages, "Static", pid, hotkey);
                if (searchHotkey == IntPtr.Zero) throw new InvalidOperationException("Search hotkey HWND missing");
                Send(searchHotkey, 0x0312, 1, (0x46 << 16) | 2);
                Thread.Sleep(100);
                stamps[1] = Send(shelf, 0x0102, 'a', 1);
                Thread.Sleep(350);
                stamps[2] = Send(shelf, 0x0100, 0x27, 1);
                Thread.Sleep(350);
                stamps[3] = Send(shelf, 0x0100, 0x1b, 1);
                Thread.Sleep(500);
            } catch (Exception e) { error = e; }
        });
        probe.Start();
        probe.Join();
        if (error != null) throw error;
        return stamps;
    }

    public static IntPtr Create(string name) {
        IntPtr desktop = CreateDesktop(name, IntPtr.Zero, IntPtr.Zero, 0, 0x01ff, IntPtr.Zero);
        if (desktop == IntPtr.Zero) throw new Win32Exception();
        return desktop;
    }

    public static int Start(string exe, string arguments, string desktop) {
        var startup = new StartupInfo { Size = Marshal.SizeOf(typeof(StartupInfo)), Desktop = desktop };
        ProcessInfo info;
        if (!CreateProcess(exe, new StringBuilder("\"" + exe + "\" " + arguments),
            IntPtr.Zero, IntPtr.Zero, false, 0x08000000, IntPtr.Zero, IntPtr.Zero, ref startup, out info))
            throw new Win32Exception();
        CloseHandle(info.Thread);
        CloseHandle(info.Process);
        return info.Pid;
    }
}
"@

function Read-Threads($ProcessId) {
    @(Get-CimInstance Win32_PerfRawData_PerfProc_Thread -Filter "IDProcess=$ProcessId")
}

for ($run = 1; $run -le $Runs; $run++) {
    $name = "shelf-perf-" + [guid]::NewGuid().ToString("N")
    $profile = Join-Path ([IO.Path]::GetFullPath($env:TEMP)) $name
    $config = Join-Path $profile config.json
    $port = Get-Random -Minimum 49000 -Maximum 49999
    $desktop = [IntPtr]::Zero
    $app = $null
    try {
        & $Agent --config $config init | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "Scratch config init failed" }
        $settings = Get-Content -LiteralPath $config -Raw | ConvertFrom-Json
        $settings | Add-Member -Force NoteProperty files_dir (Join-Path $profile files)
        $settings | Add-Member -Force NoteProperty receive_dir (Join-Path $profile received)
        $settings.shelf = @{
            hotkey = "Ctrl+Alt+Shift+F24"
            clipboard_capture = $false
            link_preview_opt_in = $false
            auto_reveal = $false
        }
        $settings | ConvertTo-Json -Depth 32 | Set-Content -LiteralPath $config -Encoding Ascii
        $desktop = [ShelfPerfDesktop]::Create($name)
        $trace = Join-Path $profile input.csv
        $previousTrace = $env:CLOUDWIND_SHELF_INPUT_TRACE
        try {
            $env:CLOUDWIND_SHELF_INPUT_TRACE = if ($InputTrace) { $trace } else { $null }
            $processId = [ShelfPerfDesktop]::Start($Agent,
                "--config `"$config`" run --bind 127.0.0.1 --port $port --ui-port $($port+1)", $name)
        } finally {
            $env:CLOUDWIND_SHELF_INPUT_TRACE = $previousTrace
        }
        $app = Get-Process -Id $processId
        $ready = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($app.HasExited -or $ready.Elapsed.TotalSeconds -gt 8) { throw "Scratch agent failed to start" }
            try {
                $null = Invoke-RestMethod -Uri "http://127.0.0.1:$($port+1)/api/status" -TimeoutSec 1 `
                    -Headers @{ "X-Slipstream-Token" = Get-Content -Raw (Join-Path (Split-Path $config) "api-token") }
                break
            } catch { Start-Sleep -Milliseconds 100 }
        } while ($true)
        Start-Sleep -Seconds 3
        $before = Read-Threads $processId
        $app.Refresh()
        $beforeCpu = $app.TotalProcessorTime.TotalMilliseconds
        Start-Sleep -Seconds $Seconds
        $after = Read-Threads $processId
        $app.Refresh()
        $cpu = $app.TotalProcessorTime.TotalMilliseconds - $beforeCpu
        $privateWs = (Get-CimInstance Win32_PerfRawData_PerfProc_Process -Filter "IDProcess=$processId").WorkingSetPrivate
        $rows = foreach ($first in ($before | Sort-Object ElapsedTime)) {
            $last = $after | Where-Object IDThread -eq $first.IDThread | Select-Object -First 1
            if (-not $last) { continue }
            $duration = ([double]$last.Timestamp_Sys100NS - [double]$first.Timestamp_Sys100NS) / 1e7
            [ordered]@{
                tid = $first.IDThread
                name = [ShelfPerfDesktop]::ThreadName($first.IDThread)
                ctx_per_second = [math]::Round(($last.ContextSwitchesPersec - $first.ContextSwitchesPersec) / $duration, 2)
                cpu_ms = ($last.PercentProcessorTime - $first.PercentProcessorTime) / 10000
            }
        }
        [ordered]@{
            run = $run
            seconds = $duration
            ctx_per_second = [math]::Round(($rows | ForEach-Object { $_.ctx_per_second } | Measure-Object -Sum).Sum, 2)
            private_bytes = $app.PrivateMemorySize64
            private_ws = $privateWs
            total_ws = $app.WorkingSet64
            peak_ws = $app.PeakWorkingSet64
            peak_commit = $app.PeakPagedMemorySize64
            cpu_ms = $cpu
            thread_count = $app.Threads.Count
            threads = @($rows)
        } | ConvertTo-Json -Depth 4 -Compress
        if ($InputTrace) {
            $stamps = [ShelfPerfDesktop]::Probe($desktop, $processId)
            [ordered]@{
                qpc_frequency = [Diagnostics.Stopwatch]::Frequency
                posted_hotkey = $stamps[0]
                posted_text = $stamps[1]
                posted_right = $stamps[2]
                posted_escape = $stamps[3]
                events = @(Import-Csv -LiteralPath $trace)
            } | ConvertTo-Json -Depth 4 -Compress
        }
    } finally {
        if ($app -and -not $app.HasExited) {
            $app.Kill()
            $app.WaitForExit()
        }
        if ($desktop -ne [IntPtr]::Zero) { [void][ShelfPerfDesktop]::CloseDesktop($desktop) }
        # The run owns this GUID-named directory under the resolved temp path.
        if (Test-Path -LiteralPath $profile) {
            $resolved = (Resolve-Path -LiteralPath $profile).Path
            if ($resolved -eq $profile) { Remove-Item -LiteralPath $resolved -Recurse -Force }
        }
    }
}
