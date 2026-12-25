# Test mode: a test picture instead of the screen, and clicks and keys are only logged.
# The variables are set in a child process, so they do not stay behind in this shell.
$karstd = Join-Path $PSScriptRoot 'target\release\karstd.exe'
cmd /c "set KARST_TEST=1&& set KARST_DRY=1&& `"$karstd`""
