# Runs the steps of "Start recording at login" in docs/recording.md on Windows: installs
# fair-witness where the installer puts it, registers the task from the docs and starts it,
# checks that the recording runs and records a file, stops it with `record stop` and removes the
# task. It changes the user's scheduled tasks, so it runs only in CI.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (git rev-parse --show-toplevel)

if ($env:CI -ne 'true') {
    throw 'this script makes fair-witness start at logon, so it runs only in CI, where CI=true'
}

$docs = 'docs/recording.md'
$fairWitness = "$env:USERPROFILE\.local\bin\fair-witness.exe"
$phd = "$env:USERPROFILE\phd"
$events = "$phd\.fair-witness\recording\events.jsonl"
$task = 'fair-witness record'

# Runs $check once a second until it returns true, for at most a minute.
function Wait-For([string] $what, [scriptblock] $check) {
    for ($i = 0; $i -lt 60; $i++) {
        if (& $check) { return }
        Start-Sleep -Seconds 1
    }
    Get-ScheduledTaskInfo -TaskName $task | Format-List | Out-String | Write-Host
    throw "no $what in a minute"
}

function Test-Running {
    Push-Location $phd
    try { $status = @(& $fairWitness record status) } finally { Pop-Location }
    Write-Host $status[0]
    $status[0] -like 'A recording of *phd is running.'
}

cargo build --locked -p fair-witness
$target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
New-Item -ItemType Directory -Force (Split-Path $fairWitness), $phd | Out-Null
Copy-Item "$target\debug\fair-witness.exe" $fairWitness

# The PowerShell block of the docs, with this runner's home folder for the example's.
$lines = Get-Content $docs
$open = [array]::IndexOf($lines, '```powershell')
$close = [array]::IndexOf($lines, '```', $open + 1)
$block = ($lines[($open + 1)..($close - 1)] -join "`n").Replace('C:\Users\ada', $env:USERPROFILE)
Invoke-Expression $block

# A runner cannot log on again, so the task starts by hand, as its logon trigger would start it.
Start-ScheduledTask -TaskName $task
Wait-For 'running recording' { Test-Running }
# The recorder holds its lock before its watch is in place, so a file written right after
# `record status` says it runs can come too early. Each try writes the file again.
Wait-For 'event for autostart.csv' {
    Set-Content "$phd\autostart.csv" '1,2'
    (Test-Path $events) -and (Select-String -Quiet -SimpleMatch '"path":"autostart.csv"' $events)
}
Push-Location $phd
try { $stopped = & $fairWitness record stop } finally { Pop-Location }
Write-Host $stopped
if ($stopped -notlike 'Stopped the recording of *phd.') { throw "record stop said: $stopped" }
if (Test-Running) { throw 'record status still says the recording runs after record stop' }

# Unregister-ScheduledTask asks before it removes the task, and CI cannot answer.
Unregister-ScheduledTask -TaskName $task -Confirm:$false
if (Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue) {
    throw "the task $task is still registered after Unregister-ScheduledTask"
}
Write-Host "The login autostart steps of $docs work."
