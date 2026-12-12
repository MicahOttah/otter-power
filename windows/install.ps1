<#
.SYNOPSIS
    Install Otter Power for Windows.

.DESCRIPTION
    Copies the three binaries into "C:\Program Files\Otter Power", registers the
    privileged helper service and starts it. The applet itself is started from
    the user's own Run key, so it runs unprivileged and never asks for elevation.

    The helper service runs as LocalSystem. It owns the machine-wide settings file in
    C:\ProgramData\OtterPower, and it re-applies them at start-up and after a resume.

    Run this from an elevated PowerShell, or right-click it and choose "Run with
    PowerShell" as an administrator.

    A release zip carries the binaries next to this script, and they are
    installed as they are. From a source checkout, the binaries are built first,
    which needs Rust and the Visual Studio build tools.

.PARAMETER SkipBuild
    From a source checkout: do not run cargo; assume the release binaries are
    already built.

.PARAMETER StartApp
    Also start the applet for the user running the installer.

.PARAMETER NoRunKey
    Do not add the applet to the Run key, so it does not start at logon.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [switch]$StartApp,
    [switch]$NoRunKey
)

$ErrorActionPreference = 'Stop'

$Root        = Split-Path -Parent $MyInvocation.MyCommand.Path
$InstallDir  = Join-Path $env:ProgramFiles 'Otter Power'
$ServiceName = 'OtterPowerHelper'
$DataDir     = Join-Path $env:ProgramData 'OtterPower'

function Write-Step($Text) {
    Write-Host "==> $Text" -ForegroundColor Cyan
}

function Write-Note($Text) {
    Write-Host "    $Text" -ForegroundColor DarkGray
}

# ---------------------------------------------------------------- administrator

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error 'This script needs Administrator rights. Start PowerShell as an administrator and run it again.'
}

# ---------------------------------------------------------------- binaries

# A release zip carries the three binaries next to this script, and they are
# installed as they are. A source checkout builds them first.
$Names = 'otter-power.exe', 'otter-powerd.exe', 'otter-xtu.exe'
$Prebuilt = @($Names | Where-Object { Test-Path (Join-Path $Root $_) }).Count -eq $Names.Count

if ($Prebuilt) {
    Write-Step 'Using the binaries next to this script'
    $Binaries = [ordered]@{}
    foreach ($name in $Names) { $Binaries[$name] = Join-Path $Root $name }
} else {
    if (-not $SkipBuild) {
        Write-Step 'Building the release binaries'
        Push-Location $Root
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) { throw "cargo build failed with $LASTEXITCODE" }
        } finally {
            Pop-Location
        }
    }

    $Binaries = [ordered]@{
        'otter-power.exe'  = Join-Path $Root 'target\release\otter-power.exe'
        'otter-powerd.exe' = Join-Path $Root 'target\release\otter-powerd.exe'
        'otter-xtu.exe'    = Join-Path $Root 'tools\otter-xtu\otter-xtu.exe'
    }

    # The helper is C#, because it has to load the XTU assemblies by reflection
    # at run time. It is built with the Roslyn compiler from the Visual Studio
    # build tools, because the compiler in the .NET Framework folder is C# 5 only.
    $HelperSource = Join-Path $Root 'tools\otter-xtu\otter-xtu.cs'
    $HelperExe    = $Binaries['otter-xtu.exe']

    $needHelper = $true
    if ((Test-Path $HelperExe) -and (Test-Path $HelperSource)) {
        if ((Get-Item $HelperExe).LastWriteTime -ge (Get-Item $HelperSource).LastWriteTime) {
            $needHelper = $false
        }
    }

    if ($needHelper) {
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
        $Roslyn = $null
        if (Test-Path $vswhere) {
            $Roslyn = & $vswhere -latest -products * -find 'MSBuild\Current\Bin\Roslyn\csc.exe' |
                Select-Object -First 1
        }
        if (-not $Roslyn) {
            throw 'could not find the Roslyn csc.exe; the Visual Studio build tools are needed for the XTU helper'
        }
        Write-Step 'Building the XTU helper'
        & $Roslyn /nologo /target:exe /platform:x64 /optimize+ "/out:$HelperExe" $HelperSource
        if ($LASTEXITCODE -ne 0) { throw "the helper did not compile (exit $LASTEXITCODE)" }
        Write-Note $HelperExe
    }
}

foreach ($name in $Binaries.Keys) {
    if (-not (Test-Path $Binaries[$name])) {
        throw "missing $($Binaries[$name]) - run the build first"
    }
}

# ------------------------------------------------------- the XTU service

# Intel XTU's own service has to be healthy. A previous session left holding the
# performance tuning mutex makes a fresh client hand back zero controls, and the
# only cure is to restart the service.
Write-Step 'Checking Intel XTU'
$xtu = Get-Service -Name 'XTU3SERVICE' -ErrorAction SilentlyContinue
if ($xtu) {
    if ($xtu.Status -ne 'Running') {
        Write-Note 'starting XTU3SERVICE'
        Start-Service -Name 'XTU3SERVICE' -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 3
    }
    Write-Note 'XTU3SERVICE is running'
} else {
    Write-Note 'XTU3SERVICE is not installed - the CPU power limits will be unavailable'
}

# ------------------------------------------------- stop a running copy

# The binaries of a running copy are locked, so stop it before copying over it.
Write-Step 'Stopping a running copy'
foreach ($proc in 'otter-power', 'otter-xtu') {
    Get-Process -Name $proc -ErrorAction SilentlyContinue | ForEach-Object {
        Write-Note "stopping $($_.ProcessName) ($($_.Id))"
        Stop-Process -Id $_.Id -Force
    }
}
$running = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($running -and $running.Status -ne 'Stopped') {
    Write-Note "stopping the $ServiceName service"
    Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
    Start-Sleep -Seconds 2
}

# ---------------------------------------------------------------- copy

Write-Step "Copying the binaries into $InstallDir"
if (-not (Test-Path $InstallDir)) {
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
}
foreach ($name in $Binaries.Keys) {
    Copy-Item $Binaries[$name] -Destination (Join-Path $InstallDir $name) -Force
    Write-Note $name
}

# ---------------------------------------------------------------- settings folder

Write-Step "Preparing $DataDir"
if (-not (Test-Path $DataDir)) {
    New-Item -ItemType Directory -Path $DataDir -Force | Out-Null
}
# The service writes the settings as LocalSystem; nobody else needs to change them.
& icacls $DataDir /grant '*S-1-5-18:(OI)(CI)F' /T /C | Out-Null

# ---------------------------------------------------------------- service

Write-Step "Registering the $ServiceName service"

$existing = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($existing) {
    Write-Note 'the service is already there - removing the old registration'
    if ($existing.Status -ne 'Stopped') {
        Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 2
    }
    & sc.exe delete $ServiceName | Out-Null
    Start-Sleep -Seconds 2
}

$exe = Join-Path $InstallDir 'otter-powerd.exe'
# New-Service goes through the SCM API, so the quoting of the path with a space
# in it is handled for us.
New-Service `
    -Name $ServiceName `
    -BinaryPathName "`"$exe`" --service" `
    -DisplayName 'Otter Power helper' `
    -StartupType Automatic | Out-Null
Write-Note $exe

# A description, so the entry in services.msc says what it is.
try {
    Get-CimInstance -ClassName Win32_Service -Filter "Name='$ServiceName'" |
        Invoke-CimMethod -MethodName SetServiceDescription -Arguments @{
            Description = 'Privileged helper for Otter Power. Owns the platform profile, the energy performance preference and the CPU power limits.'
        } | Out-Null
} catch { }

# Restart it if it ever falls over.
& sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/15000/restart/60000 | Out-Null

Write-Step 'Starting the service'
Start-Service -Name $ServiceName
Start-Sleep -Seconds 3
$state = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($state -and $state.Status -eq 'Running') {
    Write-Note 'the service is running'
} else {
    Write-Note "the service is not running: $($state.Status)"
}

# ---------------------------------------------------------------- applet

if (-not $NoRunKey) {
    Write-Step 'Adding the applet to the Run key'
    $runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    if (-not (Test-Path $runKey)) { New-Item -Path $runKey -Force | Out-Null }
    Set-ItemProperty -Path $runKey -Name 'OtterPower' -Value "`"$InstallDir\otter-power.exe`""
    Write-Note $runKey
}

if ($StartApp) {
    Write-Step 'Starting the applet'
    Start-Process (Join-Path $InstallDir 'otter-power.exe')
}

Write-Host ''
Write-Host 'Otter Power is installed.' -ForegroundColor Green
Write-Host "  binaries : $InstallDir"
Write-Host "  settings : $DataDir\settings.json"
Write-Host "  applet   : starts at logon, and lives in the notification area"
