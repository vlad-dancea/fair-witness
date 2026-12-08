# Runs the Windows steps of "Start recording at login" in docs/recording.md: installs
# fair-witness where the installer puts it, registers the task from the docs and starts it, checks
# that the recording runs without a window in a folder whose name has a space and records a file,
# then pauses it, starts it again and removes it with the docs' commands. A runner cannot log on,
# so the restart every minute after logon goes unchecked. It changes the user's scheduled tasks,
# so it runs only in CI.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
Set-Location (git rev-parse --show-toplevel)

if ($env:CI -ne 'true') {
    throw 'this script makes fair-witness start at logon, so it runs only in CI, where CI=true'
}

$docs = 'docs/recording.md'
$fairWitness = "$env:USERPROFILE\.local\bin\fair-witness.exe"
# A space in the name, as in `OneDrive - TU Wien`, needs the quotes in the docs' commands.
$phd = "$env:USERPROFILE\phd study"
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
    $status[0] -like 'A recording of *phd study is running.'
}

if ($env:FAIR_WITNESS_BIN) {
    if (-not (Test-Path -PathType Leaf $env:FAIR_WITNESS_BIN)) {
        throw "FAIR_WITNESS_BIN does not point to an existing binary: $env:FAIR_WITNESS_BIN"
    }
    $built = $env:FAIR_WITNESS_BIN
} else {
    # Build the workspace binaries so Cargo shares the same feature graph as `cargo test`.
    cargo build --locked --workspace --bins
    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { 'target' }
    $built = "$target\debug\fair-witness.exe"
}
New-Item -ItemType Directory -Force (Split-Path $fairWitness), $phd | Out-Null
Copy-Item $built $fairWitness

# The PowerShell blocks of the section in the docs, with this runner's folder for the example's.
# They register the task, pause recording, go on with it and stop it for good.
$lines = Get-Content $docs
$section = [array]::IndexOf($lines, '## Start recording at login')
$blocks = @()
for ($i = $section; $lines[$i] -notlike '## Paths*'; $i++) {
    if ($lines[$i] -eq '```powershell') { $open = $i }
    elseif ($lines[$i] -eq '```' -and $open) {
        $blocks += ($lines[($open + 1)..($i - 1)] -join "`n").Replace('C:\Users\ada\phd', $phd)
        $open = $null
    }
}
if ($blocks.Count -ne 4) { throw "expected 4 PowerShell blocks in the login section of $docs, found $($blocks.Count)" }
$register, $pause, $resume, $remove = $blocks
# The installer adds this folder to the PATH of new terminals, and the docs' commands rely on it.
$env:PATH = "$(Split-Path $fairWitness);$env:PATH"

Invoke-Expression $register
# A runner cannot log on again, so the task starts by hand, as its logon trigger would start it.
Start-ScheduledTask -TaskName $task
Wait-For 'running recording' { Test-Running }
$recorder = Get-Process fair-witness
if ($recorder.MainWindowHandle -ne 0) { throw "the recorder has the window '$($recorder.MainWindowTitle)'" }
# The recorder holds its lock before its watch is in place, so a file written right after
# `record status` says it runs can come too early. Each try writes the file again.
Wait-For 'event for autostart.csv' {
    Set-Content "$phd\autostart.csv" '1,2'
    (Test-Path $events) -and (Select-String -Quiet -SimpleMatch '"path":"autostart.csv"' $events)
}

# Disable-ScheduledTask prints the task before `record stop` prints its line.
$stopped = @(Invoke-Expression $pause)[-1]
Write-Host $stopped
if ($stopped -notlike 'Stopped the recording of *phd study.') { throw "the docs' pause said: $stopped" }
if (Test-Running) { throw 'record status still says the recording runs after the pause' }
if ((Get-ScheduledTask -TaskName $task).State -ne 'Disabled') { throw "the pause left the task $task enabled" }
$last = Get-Content $events -Tail 1 | ConvertFrom-Json
if ($last.record -ne 'stop' -or $last.reason -ne 'stopped') { throw "the recording ends with: $(Get-Content $events -Tail 1)" }

Invoke-Expression $resume | Out-Null
Wait-For 'running recording after the pause' { Test-Running }
$stopped = @(Invoke-Expression $remove)[-1]
Write-Host $stopped
if ($stopped -notlike 'Stopped the recording of *phd study.') { throw "the docs' removal said: $stopped" }
if (Test-Running) { throw 'record status still says the recording runs after the removal' }
if (Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue) {
    throw "the task $task is still registered after the docs' removal"
}
Write-Host "The login autostart steps of $docs work."
