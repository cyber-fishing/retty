# Only run the install/uninstall smoke test on a fresh GitHub-hosted VM.
$ErrorActionPreference = 'Stop'
if ($env:RETTY_RUNNER_ENVIRONMENT -ne 'github-hosted' -or $env:OS -ne 'Windows_NT') {
    throw 'Requires a disposable GitHub-hosted Windows runner.'
}
Set-Location (Join-Path $PSScriptRoot '..')
$version = ((cargo pkgid -p retty --locked) -split '[#@]')[-1]
if ($LASTEXITCODE -ne 0) { throw 'Cannot determine the package version.' }
$root = Join-Path $env:LOCALAPPDATA 'Programs\Retty'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Retty.lnk'
if ((Test-Path $root) -or (Test-Path $shortcut)) { throw 'Retty already installed.' }
$base = Join-Path $env:CARGO_TARGET_DIR "installers\Retty-$version-windows-x86_64"
$zip = (Get-Item "$base.zip").FullName
$msi = (Get-Item "$base.msi").FullName
$smoke = Join-Path $env:RUNNER_TEMP 'Retty smoke test'
New-Item -ItemType Directory -Path $smoke | Out-Null
foreach ($file in $zip, $msi) {
    $expected = ((Get-Content "$file.sha256") -split '\s+')[0]
    if ((Get-FileHash $file -Algorithm SHA256).Hash -ne $expected) { throw "SHA-256 mismatch for $file" }
}

function Test-RettyBinary([string]$Exe) {
    $versionLine = (& $Exe --version | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $versionLine -ne "retty $version") {
        throw "$Exe did not report the expected version. Got '$versionLine'."
    }
}
function Test-InstalledTerminal([string]$Exe) {
    # The real app must be able to start a native Windows shell through ConPTY.
    # Use ComSpec (cmd.exe) so PSReadLine startup does not flush early init input.
    $env:RETTY_CONFIG_DIR = Join-Path $smoke 'settings'
    $env:RETTY_SHELL = if ($env:ComSpec) { $env:ComSpec } else { 'cmd.exe' }
    New-Item -ItemType Directory -Path $env:RETTY_CONFIG_DIR | Out-Null
    $fixture = @{
        machines = @(@{ id = 'local'; name = 'Test machine' })
        pages = @(@{ id = 'test'; name = 'Test'; machine_id = 'local'; cwd = $smoke
                      init = @('echo RETTY_PTY_OK > shell-ready.txt') })
        active_page_id = 'test'
        show_tray = $false
    }
    $fixture | ConvertTo-Json -Depth 6 | Set-Content "$env:RETTY_CONFIG_DIR\config.json" -Encoding utf8NoBOM
    $app = Start-Process -FilePath $Exe -WorkingDirectory $smoke -PassThru
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(45)
        do {
            if ($app.HasExited) { throw "Retty exited during startup with code $($app.ExitCode)" }
            if ((Test-Path "$smoke\shell-ready.txt") -and
                (Select-String -Quiet -Path "$smoke\shell-ready.txt" -SimpleMatch 'RETTY_PTY_OK')) {
                Write-Output 'Installed terminal started a shell and ran a command through ConPTY.'
                return
            }
            Start-Sleep -Milliseconds 250
        } while ([DateTime]::UtcNow -lt $deadline)
        throw 'The installed terminal could not run its page command.'
    } finally {
        if (!$app.HasExited) {
            [void]$app.CloseMainWindow()
            if (!$app.WaitForExit(5000)) { $app.Kill($true); $app.WaitForExit() }
        }
    }
}
function Invoke-RettyInstaller([string]$Operation) {
    $log = Join-Path $smoke "$Operation.log"
    $process = Start-Process msiexec.exe -Wait -PassThru -ArgumentList ('/{0} "{1}" /qn /norestart /l*v "{2}"' -f $Operation,$msi,$log)
    if ($process.ExitCode -ne 0) {
        Get-Content $log -Tail 60
        throw "msiexec failed with $($process.ExitCode)"
    }
}
function Test-BundledHelpers([string]$BaseDir) {
    foreach ($arch in 'x86_64', 'aarch64') {
        $helper = Join-Path $BaseDir "helpers\retty-net-helper-linux-$arch"
        if (!(Test-Path $helper)) { throw "Missing bundled Linux helper: $helper" }
        $bytes = [IO.File]::ReadAllBytes($helper)
        if ($bytes.Length -lt 4 -or $bytes[0] -ne 0x7F -or $bytes[1] -ne 0x45 -or $bytes[2] -ne 0x4C -or $bytes[3] -ne 0x46) {
            throw "Bundled Linux helper is not a valid ELF binary: $helper"
        }
    }
}
Expand-Archive $zip -DestinationPath $smoke
Test-RettyBinary "$smoke\Retty\retty.exe"
Test-BundledHelpers "$smoke\Retty"
Invoke-RettyInstaller 'i'
try {
    Test-RettyBinary "$root\retty.exe"
    Test-BundledHelpers $root
    if (!(Test-Path $shortcut)) { throw 'Missing Start menu shortcut.' }
    Test-InstalledTerminal "$root\retty.exe"
} finally {
    Invoke-RettyInstaller 'x'
}
if ((Test-Path "$root\retty.exe") -or (Test-Path "$root\helpers") -or (Test-Path $shortcut)) { throw 'Incomplete uninstall.' }
