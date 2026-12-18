# Builds the release programs and the Windows installer:  target\installer\Airhop-<version>-windows-x64-setup.exe
# Needs Rust (MSVC) and Inno Setup 6 (winget install JRSoftware.InnoSetup).
# cargo writes progress to stderr, which Windows PowerShell 5 would treat as an error: check exit codes instead
$ErrorActionPreference = 'Continue'
$root = Resolve-Path (Join-Path $PSScriptRoot '..\..')
Set-Location $root

cargo build --release -p airhop-gui -p airhop-daemon -p airhop-cli
if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }

$version = (Select-String -Path 'Cargo.toml' -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { $iscc = (Get-Command ISCC.exe -ErrorAction SilentlyContinue).Source }
if (-not $iscc) { throw 'Inno Setup 6 was not found (winget install JRSoftware.InnoSetup)' }

& $iscc "/DAppVersion=$version" "/DBinDir=$root\target\release" "$PSScriptRoot\airhop.iss"
if ($LASTEXITCODE -ne 0) { throw 'the installer build failed' }
Get-ChildItem "$root\target\installer\*.exe" | Select-Object Name, Length
