<#
.SYNOPSIS
    Build Otter Power for Windows and pack a release zip.

.DESCRIPTION
    Builds the applet and the helper service with cargo, builds the XTU helper
    with the Roslyn compiler from the Visual Studio build tools, and packs the
    three binaries with the install and uninstall scripts, the README and the
    licence into dist\otter-power-windows-<version>.zip.

    Needs Rust (x86_64-pc-windows-msvc) and the Visual Studio build tools. The
    zip itself needs neither: the C runtime is linked statically.

.PARAMETER Version
    The version in the zip's name. Defaults to the workspace version in
    Cargo.toml.
#>
[CmdletBinding()]
param(
    [string]$Version
)

$ErrorActionPreference = 'Stop'

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path

function Write-Step($Text) {
    Write-Host "==> $Text" -ForegroundColor Cyan
}

if (-not $Version) {
    $line = Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' |
        Select-Object -First 1
    if (-not $line) { throw 'could not read the version from Cargo.toml' }
    $Version = $line.Matches[0].Groups[1].Value
}

Write-Step 'Building the release binaries'
Push-Location $Root
try {
    & cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with $LASTEXITCODE" }
} finally {
    Pop-Location
}

Write-Step 'Building the XTU helper'
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $vswhere)) { throw 'vswhere.exe not found; install the Visual Studio build tools' }
$Roslyn = & $vswhere -latest -products * -find 'MSBuild\Current\Bin\Roslyn\csc.exe' | Select-Object -First 1
if (-not $Roslyn) { throw 'could not find the Roslyn csc.exe' }
$HelperExe = Join-Path $Root 'tools\otter-xtu\otter-xtu.exe'
& $Roslyn /nologo /target:exe /platform:x64 /optimize+ "/out:$HelperExe" (Join-Path $Root 'tools\otter-xtu\otter-xtu.cs')
if ($LASTEXITCODE -ne 0) { throw "the helper did not compile (exit $LASTEXITCODE)" }

$Name    = "otter-power-windows-$Version"
$Dist    = Join-Path $Root 'dist'
$Staging = Join-Path $Dist $Name
if (Test-Path $Staging) { Remove-Item $Staging -Recurse -Force }
New-Item -ItemType Directory -Path $Staging -Force | Out-Null

Write-Step "Packing $Name.zip"
$Files = @(
    (Join-Path $Root 'target\release\otter-power.exe'),
    (Join-Path $Root 'target\release\otter-powerd.exe'),
    $HelperExe,
    (Join-Path $Root 'install.ps1'),
    (Join-Path $Root 'uninstall.ps1'),
    (Join-Path $Root 'README.md'),
    (Join-Path $Root '..\LICENSE')
)
foreach ($file in $Files) {
    if (-not (Test-Path $file)) { throw "missing $file" }
    Copy-Item $file -Destination $Staging
}

$Zip = Join-Path $Dist "$Name.zip"
if (Test-Path $Zip) { Remove-Item $Zip -Force }
Compress-Archive -Path (Join-Path $Staging '*') -DestinationPath $Zip
Remove-Item $Staging -Recurse -Force

$hash = (Get-FileHash $Zip -Algorithm SHA256).Hash.ToLower()
Write-Host ''
Write-Host "$Zip" -ForegroundColor Green
Write-Host "sha256 $hash"
