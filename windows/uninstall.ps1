<#
.SYNOPSIS
    Remove Otter Power for Windows.

.DESCRIPTION
    Stops and removes the helper service, takes the applet out of the user's Run key
    and deletes the installed files. The saved settings are left alone unless
    -Purge is given, so a later install picks up where this one left off.

    Run this from an elevated PowerShell.
#>
[CmdletBinding()]
param(
    [switch]$Purge
)

$ErrorActionPreference = 'Stop'

$InstallDir  = Join-Path $env:ProgramFiles 'Otter Power'
$ServiceName = 'OtterPowerHelper'
$DataDir     = Join-Path $env:ProgramData 'OtterPower'

function Write-Step($Text) {
    Write-Host "==> $Text" -ForegroundColor Cyan
}

function Write-Note($Text) {
    Write-Host "    $Text" -ForegroundColor DarkGray
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Error 'This script needs Administrator rights. Start PowerShell as an administrator and run it again.'
}

# ---------------------------------------------------------------- applet

Write-Step 'Stopping the applet'
Get-Process -Name 'otter-power' -ErrorAction SilentlyContinue | ForEach-Object {
    Write-Note "stopping $($_.Id)"
    Stop-Process -Id $_.Id -Force
}

Write-Step 'Taking the applet out of the Run key'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
if (Test-Path $runKey) {
    Remove-ItemProperty -Path $runKey -Name 'OtterPower' -ErrorAction SilentlyContinue
}

# ---------------------------------------------------------------- service

Write-Step "Removing the $ServiceName service"
$service = Get-Service -Name $ServiceName -ErrorAction SilentlyContinue
if ($service) {
    if ($service.Status -ne 'Stopped') {
        Stop-Service -Name $ServiceName -Force -ErrorAction SilentlyContinue
        Start-Sleep -Seconds 2
    }
    & sc.exe delete $ServiceName | Out-Null
}

# ---------------------------------------------------------------- files

Write-Step 'Deleting the installed files'
if (Test-Path $InstallDir) {
    Remove-Item $InstallDir -Recurse -Force
}

if ($Purge) {
    Write-Step 'Deleting the saved settings'
    if (Test-Path $DataDir) {
        Remove-Item $DataDir -Recurse -Force
    }
    $panelDir = Join-Path $env:LOCALAPPDATA 'OtterPower'
    if (Test-Path $panelDir) {
        Remove-Item $panelDir -Recurse -Force
    }
}

Write-Host ''
Write-Host 'Otter Power has been removed.' -ForegroundColor Green
