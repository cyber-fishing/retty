# Build a per-user x64 MSI and a self-contained ZIP with WiX 3.
$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw 'Run on x64 Windows with MSVC, Windows SDK and WiX 3.' }
Set-Location (Join-Path $PSScriptRoot '..')

function Invoke-BuildTool([string]$Program, [string[]]$Arguments) {
    & $Program @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Program exited with $LASTEXITCODE" }
}

$wix = if ($env:WIX) { Join-Path $env:WIX 'bin' } else { (Get-Command candle.exe).DirectoryName }
$sdk = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'
$rc = Get-ChildItem "$sdk\*\x64\rc.exe" | Sort-Object FullName -Descending | Select-Object -First 1
if (!$rc) { throw 'Cannot find rc.exe in the Windows SDK.' }
$version = ((cargo pkgid -p retty --locked) -split '[#@]')[-1]
if ($LASTEXITCODE -ne 0 -or $version -notmatch '^\d+\.\d+\.\d+$') { throw 'MSI needs a numeric x.y.z version.' }
if (!$env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR = 'target' }
$target = [IO.Path]::GetFullPath($env:CARGO_TARGET_DIR, $PWD.Path)
$dest = Join-Path $target 'installers'
$work = Join-Path $target ("installer-" + [guid]::NewGuid().ToString('N'))
$root = Join-Path $work 'Retty'
$base = "Retty-$version-windows-x86_64"
if (Test-Path $dest) { Remove-Item -LiteralPath $dest -Recurse -Force }
New-Item -ItemType Directory -Force -Path $root, $dest | Out-Null
try {
    $resource = Join-Path $work 'Retty.res'
    '1 ICON "assets/retty.ico"' | Set-Content "$work\Retty.rc" -Encoding ascii
    Invoke-BuildTool $rc.FullName @('/nologo','/fo',$resource,"$work\Retty.rc")
    Invoke-BuildTool cargo @('rustc','--locked','--release','--package','retty','--bin','retty',
        '--target','x86_64-pc-windows-msvc','--','-C',"link-arg=$resource")
    Copy-Item "$target\x86_64-pc-windows-msvc\release\retty.exe" $root
    Copy-Item README.md, assets/retty.ico, assets/fonts/Manrope-OFL.txt, assets/Lucide-LICENSE.txt $root
    Copy-Item assets/fonts/OFL.txt "$root\JetBrainsMono-OFL.txt"
    Compress-Archive -Path $root -DestinationPath "$work\$base.zip"
    Invoke-BuildTool "$wix\candle.exe" @('-nologo','-arch','x64',"-dSource=$root","-dVersion=$version",
        '-out',"$work\Retty.wixobj",'scripts/windows/Retty.wxs')
    Invoke-BuildTool "$wix\light.exe" @('-nologo','-out',"$work\$base.msi","$work\Retty.wixobj")
    foreach ($file in "$base.msi", "$base.zip") {
        $hash = (Get-FileHash "$work\$file" -Algorithm SHA256).Hash.ToLowerInvariant()
        [IO.File]::WriteAllText("$work\$file.sha256", "$hash  $file`n", [Text.Encoding]::ASCII)
        Move-Item "$work\$file", "$work\$file.sha256" -Destination $dest -Force
        Write-Output "Packaged $dest\$file"
    }
} finally {
    Remove-Item -LiteralPath $work -Recurse -Force
}
