# Installs Karst as a Windows service. Windows asks for permission once.
# The first time, say where your Karst Relay is:  .\install-service.ps1 wss://your-relay.example
param([string]$Relay = '')
# The programs: built here, or next to this script in an unpacked package.
$karst = Join-Path $PSScriptRoot 'target\release\karst.exe'
if (-not (Test-Path $karst)) { $karst = Join-Path $PSScriptRoot 'karst.exe' }
$log = Join-Path $PSScriptRoot 'install-service.log'
$steps = "`"$karst`" service install"
if ($Relay) { $steps += " && `"$env:ProgramFiles\Karst\karst.exe`" relay `"$Relay`"" }
Start-Process -Verb RunAs -Wait -WindowStyle Hidden cmd -ArgumentList "/c `"$steps > `"$log`" 2>&1`""
Get-Content $log
