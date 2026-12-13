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
function Invoke-RettyInstaller([string]$Operation) {
    $log = Join-Path $smoke "$Operation.log"
    $process = Start-Process msiexec.exe -Wait -PassThru -ArgumentList ('/{0} "{1}" /qn /norestart /l*v "{2}"' -f $Operation,$msi,$log)
    if ($process.ExitCode -ne 0) {
        Get-Content $log -Tail 60
        throw "msiexec failed with $($process.ExitCode)"
    }
}
Expand-Archive $zip -DestinationPath $smoke
Test-RettyBinary "$smoke\Retty\retty.exe"
Invoke-RettyInstaller 'i'
try {
    Test-RettyBinary "$root\retty.exe"
    if (!(Test-Path $shortcut)) { throw 'Missing Start menu shortcut.' }
} finally {
    Invoke-RettyInstaller 'x'
}
if ((Test-Path "$root\retty.exe") -or (Test-Path $shortcut)) { throw 'Incomplete uninstall.' }
