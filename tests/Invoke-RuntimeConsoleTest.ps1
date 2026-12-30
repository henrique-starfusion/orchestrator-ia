#Requires -Version 5.1
param([string]$Node, [string]$Cli, [string]$Project)
$ErrorActionPreference = 'Stop'
Add-Type @'
using System.Runtime.InteropServices;
public static class RuntimeTestConsole {
    [DllImport("kernel32.dll")] public static extern bool FreeConsole();
    [DllImport("kernel32.dll")] public static extern bool AllocConsole();
    [DllImport("kernel32.dll")] public static extern bool SetConsoleCtrlHandler(System.IntPtr handler, bool add);
    [DllImport("kernel32.dll")] public static extern bool GenerateConsoleCtrlEvent(uint signal, uint group);
    [StructLayout(LayoutKind.Sequential)]
    private struct StartupInfo {
        public int cb;
        public System.IntPtr reserved, desktop, title;
        public int x, y, xSize, ySize, xChars, yChars, fill, flags;
        public short show, reservedLength;
        public System.IntPtr reservedBytes, stdin, stdout, stderr;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct ProcessInfo {
        public System.IntPtr process, thread;
        public int pid, tid;
    }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool CreateProcess(string application, System.Text.StringBuilder command,
        System.IntPtr processAttributes, System.IntPtr threadAttributes, bool inheritHandles,
        uint flags, System.IntPtr environment, string directory,
        ref StartupInfo startup, out ProcessInfo process);
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(System.IntPtr handle);
    public static System.Diagnostics.Process Start(string node, string cli, string project) {
        var startup = new StartupInfo { cb = Marshal.SizeOf(typeof(StartupInfo)) };
        var command = new System.Text.StringBuilder("\"" + node + "\" \"" + cli + "\" run --prompt x");
        ProcessInfo process;
        // Flags zero: share this console and do not disable Ctrl+C with CREATE_NEW_PROCESS_GROUP.
        if (!CreateProcess(node, command, System.IntPtr.Zero, System.IntPtr.Zero, false,
            0, System.IntPtr.Zero, project, ref startup, out process))
            throw new System.ComponentModel.Win32Exception(Marshal.GetLastWin32Error());
        try {
            var child = System.Diagnostics.Process.GetProcessById(process.pid);
            // Retain a handle while the child is alive so ExitCode remains available after it exits.
            if (child.Handle == System.IntPtr.Zero)
                throw new System.InvalidOperationException("Could not retain launcher process handle");
            return child;
        }
        finally { CloseHandle(process.thread); CloseHandle(process.process); }
    }
}
'@
[void][RuntimeTestConsole]::FreeConsole()
if (-not [RuntimeTestConsole]::AllocConsole()) { throw 'AllocConsole failed' }
if (-not [RuntimeTestConsole]::SetConsoleCtrlHandler([IntPtr]::Zero, $false)) { throw 'Could not enable Ctrl+C before launching' }
$child = [RuntimeTestConsole]::Start($Node, $Cli, $Project)
function Wait-Marker([string]$Name) {
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    while (-not (Test-Path -LiteralPath (Join-Path $Project $Name))) {
        if ($child.HasExited) { throw "Launcher exited before $Name" }
        if ($deadline.Elapsed.TotalSeconds -ge 60) { throw "Timed out waiting for $Name" }
        Start-Sleep -Milliseconds 50
    }
}
try {
    Wait-Marker 'ready'
    if (-not [RuntimeTestConsole]::SetConsoleCtrlHandler([IntPtr]::Zero, $true)) { throw 'SetConsoleCtrlHandler failed' }
    if (-not [RuntimeTestConsole]::GenerateConsoleCtrlEvent(0, 0)) { throw 'GenerateConsoleCtrlEvent failed' }
    Wait-Marker 'interrupted'
    if ($child.HasExited) { throw 'Launcher exited before cleanup' }
    [IO.File]::WriteAllText((Join-Path $Project 'finish'), '')
    if (-not $child.WaitForExit(60000)) { throw 'Launcher did not exit after cleanup' }
    $launcherExit = $child.ExitCode
    [IO.File]::WriteAllText((Join-Path $Project 'launcher-exit'), [string]$launcherExit)
} finally {
    [IO.File]::WriteAllText((Join-Path $Project 'finish'), '')
    if (-not $child.HasExited) { $child.Kill() }
    [void][RuntimeTestConsole]::FreeConsole()
}
exit 0
