# End-to-end native Windows GUI + ConPTY automated test using Win32 SendInput & MoveWindow.
# Runs against a real Retty window with an isolated RETTY_CONFIG_DIR.
$ErrorActionPreference = 'Stop'

if ($env:OS -ne 'Windows_NT') {
    throw 'test-windows-desktop.ps1 must run on Windows.'
}

Set-Location (Join-Path $PSScriptRoot '..')

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
$exe = if ($env:RETTY_TEST_BIN) {
    $env:RETTY_TEST_BIN
} elseif (Test-Path (Join-Path $targetDir 'debug\retty.exe')) {
    (Resolve-Path (Join-Path $targetDir 'debug\retty.exe')).Path
} elseif (Test-Path (Join-Path $targetDir 'release\retty.exe')) {
    (Resolve-Path (Join-Path $targetDir 'release\retty.exe')).Path
} else {
    throw "retty.exe not found under $targetDir (build with cargo build --bin retty --locked first)"
}

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
using System.Threading;

public static class Win32Driver {
    [StructLayout(LayoutKind.Sequential)]
    public struct INPUT {
        public uint type;
        public InputUnion U;
    }

    [StructLayout(LayoutKind.Explicit)]
    public struct InputUnion {
        [FieldOffset(0)] public MOUSEINPUT mi;
        [FieldOffset(0)] public KEYBDINPUT ki;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSEINPUT {
        public int dx;
        public int dy;
        public uint mouseData;
        public uint dwFlags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct KEYBDINPUT {
        public ushort wVk;
        public ushort wScan;
        public uint dwFlags;
        public uint time;
        public UIntPtr dwExtraInfo;
    }

    public const uint INPUT_KEYBOARD = 1;
    public const uint KEYEVENTF_KEYUP = 0x0002;
    public const uint KEYEVENTF_UNICODE = 0x0004;

    [DllImport("user32.dll", SetLastError = true)]
    public static extern uint SendInput(uint nInputs, INPUT[] pInputs, int cbSize);

    [DllImport("user32.dll")]
    public static extern bool SetForegroundWindow(IntPtr hWnd);

    [DllImport("user32.dll")]
    public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);

    [DllImport("user32.dll")]
    public static extern bool MoveWindow(IntPtr hWnd, int X, int Y, int nWidth, int nHeight, bool bRepaint);

    public static void SendVk(ushort vk, bool ctrl) {
        if (ctrl) {
            SendKeyEvent(0x11, 0, 0);
        }
        SendKeyEvent(vk, 0, 0);
        Thread.Sleep(25);
        SendKeyEvent(vk, 0, KEYEVENTF_KEYUP);
        if (ctrl) {
            SendKeyEvent(0x11, 0, KEYEVENTF_KEYUP);
        }
        Thread.Sleep(40);
    }

    public static void SendText(string text) {
        foreach (char ch in text) {
            SendKeyEvent(0, (ushort)ch, KEYEVENTF_UNICODE);
            SendKeyEvent(0, (ushort)ch, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP);
            Thread.Sleep(15);
        }
    }

    private static void SendKeyEvent(ushort vk, ushort scan, uint flags) {
        INPUT[] inputs = new INPUT[1];
        inputs[0].type = INPUT_KEYBOARD;
        inputs[0].U.ki.wVk = vk;
        inputs[0].U.ki.wScan = scan;
        inputs[0].U.ki.dwFlags = flags;
        SendInput(1, inputs, Marshal.SizeOf(typeof(INPUT)));
    }
}
"@

$workRoot = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [System.IO.Path]::GetTempPath() }
$work = Join-Path $workRoot ("retty-win-ui-" + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$cfgDir = Join-Path $work 'config'
New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null

$oldCfg = $env:RETTY_CONFIG_DIR
$oldShell = $env:RETTY_SHELL
$env:RETTY_CONFIG_DIR = $cfgDir
$env:RETTY_SHELL = if ($env:ComSpec) { $env:ComSpec } else { 'cmd.exe' }

$fixture = @{
    machines = @(@{ id = 'local'; name = 'Windows CI' })
    pages = @(@{
        id = 'win-ui'
        name = 'Windows UI'
        machine_id = 'local'
        cwd = $work
        init = @('echo CONPTY_READY > ready.txt')
    })
    active_page_id = 'win-ui'
    show_tray = $false
}
$fixture | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $cfgDir 'config.json') -Encoding utf8NoBOM

function Wait-FileMatch([string]$Path, [string]$Needle, [int]$Seconds, [System.Diagnostics.Process]$Proc) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($Proc.HasExited) {
            throw "Retty exited early with code $($Proc.ExitCode) while waiting for $Path"
        }
        if ((Test-Path $Path) -and (Select-String -Quiet -Path $Path -SimpleMatch $Needle)) {
            return
        }
        Start-Sleep -Milliseconds 150
    }
    $actual = if (Test-Path $Path) { Get-Content $Path -Raw } else { '<missing>' }
    throw "Timed out waiting for '$Needle' in $Path (actual: $actual)"
}

$app = Start-Process -FilePath $exe -WorkingDirectory $work -PassThru
try {
    # 1. Wait for ConPTY init command and native Win32 window handle.
    Wait-FileMatch -Path (Join-Path $work 'ready.txt') -Needle 'CONPTY_READY' -Seconds 45 -Proc $app

    $hwnd = [IntPtr]::Zero
    $winDeadline = [DateTime]::UtcNow.AddSeconds(20)
    while ([DateTime]::UtcNow -lt $winDeadline) {
        if ($app.HasExited) {
            throw "Retty exited before window became ready (code $($app.ExitCode))"
        }
        $app.Refresh()
        if ($app.MainWindowHandle -ne [IntPtr]::Zero) {
            $hwnd = $app.MainWindowHandle
            break
        }
        Start-Sleep -Milliseconds 150
    }
    if ($hwnd -eq [IntPtr]::Zero) {
        throw 'Retty never exposed a Win32 MainWindowHandle'
    }

    # 2. Bring window to front and exercise native Win32 resizes (narrow -> wide -> normal).
    [void][Win32Driver]::ShowWindow($hwnd, 9)
    [void][Win32Driver]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 400
    foreach ($dim in @(@(520, 380), @(1240, 780), @(960, 640))) {
        [void][Win32Driver]::MoveWindow($hwnd, 40, 40, $dim[0], $dim[1], $true)
        Start-Sleep -Milliseconds 250
    }

    # 3. Exercise real shortcut open/dismiss (Ctrl+F -> Escape), then send real Win32 keyboard input.
    [void][Win32Driver]::SetForegroundWindow($hwnd)
    Start-Sleep -Milliseconds 200
    [Win32Driver]::SendVk(0x46, $true)   # Ctrl+F (open search)
    Start-Sleep -Milliseconds 150
    [Win32Driver]::SendVk(0x1B, $false)  # Escape (close search, return focus to terminal)
    Start-Sleep -Milliseconds 200

    [Win32Driver]::SendText('echo WIN_SENDINPUT_OK>typed.txt')
    [Win32Driver]::SendVk(0x0D, $false)  # Enter
    Wait-FileMatch -Path (Join-Path $work 'typed.txt') -Needle 'WIN_SENDINPUT_OK' -Seconds 20 -Proc $app

    # 4. Verify Unicode SendInput + UTF-8 codepage through ConPTY.
    # Run `chcp 65001` as a separate command first so cmd.exe returns to its
    # prompt loop and refreshes CurrentCP before redirecting UTF-8 to a file.
    [Win32Driver]::SendText('chcp 65001>nul && echo CP_READY>cp.txt')
    [Win32Driver]::SendVk(0x0D, $false)
    Wait-FileMatch -Path (Join-Path $work 'cp.txt') -Needle 'CP_READY' -Seconds 15 -Proc $app
    Start-Sleep -Milliseconds 250

    [Win32Driver]::SendText('echo WIN_UTF8_中文_OK>utf8.txt')
    [Win32Driver]::SendVk(0x0D, $false)
    Wait-FileMatch -Path (Join-Path $work 'utf8.txt') -Needle 'WIN_UTF8_中文_OK' -Seconds 20 -Proc $app

    Write-Output 'Windows native desktop window + Win32 SendInput + MoveWindow + ConPTY verified.'
} finally {
    if (!$app.HasExited) {
        [void]$app.CloseMainWindow()
        if (!$app.WaitForExit(8000)) {
            $app.Kill($true)
            $app.WaitForExit()
        }
    }
    $env:RETTY_CONFIG_DIR = $oldCfg
    $env:RETTY_SHELL = $oldShell
    Remove-Item -Path $work -Recurse -Force -ErrorAction SilentlyContinue
}
