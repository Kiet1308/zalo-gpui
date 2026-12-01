# Startup time, memory and idle CPU of a build. Usage: measure.ps1 <exe> [args...]
param([Parameter(Mandatory)][string]$Exe, [Parameter(ValueFromRemainingArguments)][string[]]$Rest)

$sw = [Diagnostics.Stopwatch]::StartNew()
$p = if ($Rest) { Start-Process $Exe -ArgumentList $Rest -PassThru } else { Start-Process $Exe -PassThru }
while ($p.MainWindowHandle -eq 0 -and $sw.ElapsedMilliseconds -lt 15000 -and -not $p.HasExited) {
    Start-Sleep -Milliseconds 5
    $p.Refresh()
}
"window   {0} ms" -f $sw.ElapsedMilliseconds

function Show($label) {
    $p.Refresh()
    "{0,-8} working set {1,6:n1} MB   private {2,6:n1} MB   threads {3}" -f $label, ($p.WorkingSet64 / 1MB), ($p.PrivateMemorySize64 / 1MB), $p.Threads.Count
}

Start-Sleep 4
Show "opened"
$cpu = $p.TotalProcessorTime.TotalMilliseconds
Start-Sleep 10
$p.Refresh()
"idle     {0:n0} ms CPU over 10 s" -f ($p.TotalProcessorTime.TotalMilliseconds - $cpu)

# Closing the window leaves the engine in the tray.
[void]$p.CloseMainWindow()
Start-Sleep 4
if ($p.HasExited) { "tray     process exited" } else {
    Show "tray"
    Stop-Process $p -Force -Confirm:$false
}
