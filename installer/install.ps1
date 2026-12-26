<#
.SYNOPSIS
    Installs, upgrades and removes PlayoutTranscode. PlayoutTranscode-Setup.exe runs this; so can a person, as administrator.

.DESCRIPTION
    Register    (no -Action) The files are in this folder already: make the service and start it.
    Check       What would be interrupted now. Changes nothing.
    Install     Put the files of -From in place of the ones in -InstallDir.
    Previous    Back to the version before the last upgrade, which is kept in <InstallDir>\previous.
    Uninstall   Remove the service and the program. Settings, database, sidecars and media stay.

    An upgrade stops the service, moves the old files aside, moves the new ones in, and starts it.
    If anything in this goes wrong, also if the new version does not come up, the old files go back
    and the old version starts. If the PC goes down half way, the next run puts it right.

    The service runs `service-run`, the entry point of the Service Control Manager, and not `run`: that
    one is a console program, and its start fails with error 1053. The account is NT AUTHORITY\LocalService:
    it needs the media folders and nothing else. It cannot write under Program Files, so everything that
    changes is in %ProgramData%\PlayoutTranscode.

    Exit codes: 0 done. 10 something is running that has to be interrupted: again with -Yes. 20 not done, and
    nothing was changed. 21 not done, the version before is back. 22 not done, and a person has to look.
#>
[CmdletBinding()]
param(
    [ValidateSet("Register", "Check", "Install", "Previous", "Uninstall", "None")][string]$Action = "Register",
    [string]$InstallDir = $PSScriptRoot,
    [string]$From = "",
    # Interrupt encodes, and go on while the channel may be on air.
    [switch]$Yes,
    [ValidateSet("en", "el")][string]$Language = "en",
    # The last message goes here too, for the window of the installer.
    [string]$Report = "",
    [int]$StopLimit = 90,
    [int]$StartLimit = 120
)
$ErrorActionPreference = "Stop"
$ServiceName = "PlayoutTranscode"
$Account = "NT AUTHORITY\LocalService"
$ExeName = "PlayoutTranscode.exe"
$OnlyOne = "Global\PlayoutTranscodeInstaller"

# ---- Windows. The tests put their own in place of these. -----------------------------------------

function Get-Svc {
    $s = Get-CimInstance Win32_Service -Filter "Name='$ServiceName'"
    if ($s) { @{ State = $s.State; ProcessId = [int]$s.ProcessId; Path = $s.PathName; Account = $s.StartName } }
}
function Send-SvcStop { & sc.exe stop $ServiceName | Out-Null }
function Send-SvcStart { & sc.exe start $ServiceName | Out-Null }
# Not sc.exe: Windows PowerShell loses the quotes that a path inside an argument needs.
function New-Svc($path) {
    $r = Invoke-CimMethod -ClassName Win32_Service -MethodName Create -Arguments @{
        Name = $ServiceName; DisplayName = "PlayoutTranscode Media Service"; PathName = $path; ServiceType = [byte]16
        ErrorControl = [byte]1; StartMode = "Automatic"; DesktopInteract = $false; StartName = $Account; StartPassword = ""
    }
    if ($r.ReturnValue -ne 0) { throw "Windows did not make the service ($($r.ReturnValue))" }
    & sc.exe description $ServiceName "Automated broadcast media transcoding service" | Out-Null
    # After a crash: again in 5 s, then 30 s, then every 60 s. Counted from zero every day.
    & sc.exe failure $ServiceName reset= 86400 actions= restart/5000/restart/30000/restart/60000 | Out-Null
}
function Set-SvcPath($path) {
    $r = Get-CimInstance Win32_Service -Filter "Name='$ServiceName'" | Invoke-CimMethod -MethodName Change -Arguments @{ PathName = $path }
    if ($r.ReturnValue -ne 0) { throw "Windows did not change the path of the service ($($r.ReturnValue))" }
}
function Remove-Svc {
    & sc.exe delete $ServiceName | Out-Null
    # Not at once: it waits for whoever has it open, such as services.msc.
    for ($i = 0; $i -lt 30 -and (Get-Svc); $i++) { Start-Sleep -Milliseconds 500 }
    if (Get-Svc) { Log "The service goes away when services.msc is closed, or at the next start of the PC." }
}
function Get-Programs {
    Get-CimInstance Win32_Process | ForEach-Object { @{ Id = [int]$_.ProcessId; Parent = [int]$_.ParentProcessId; Name = $_.Name; Path = $_.ExecutablePath } }
}
function Grant-DataDir {
    & icacls.exe $script:DataDir /grant "${Account}:(OI)(CI)M" /T /C /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { Log "icacls returned $LASTEXITCODE. The service may not be able to write to $script:DataDir." }
}
function Get-LinkFolders { [Environment]::GetFolderPath("CommonDesktopDirectory"), (Join-Path ([Environment]::GetFolderPath("CommonPrograms")) $ServiceName) }

# ---- Small things --------------------------------------------------------------------------------

function Say($en, $el) { if ($Language -eq "el") { $el } else { $en } }
function Log($text) {
    Write-Host $text
    if (-not $script:LogFile) { return }
    try { [IO.File]::AppendAllText($script:LogFile, "$(Get-Date -Format s)  $text`r`n") } catch { }
}
function Stop-With([int]$code, $text) { $e = New-Object Exception $text; $e.Data["code"] = $code; throw $e }
function Test-Any($path) { Test-Path -LiteralPath $path }
function Remove-Tree($path) { if (Test-Any $path) { Remove-Item -LiteralPath $path -Recurse -Force } }
# A scanner of viruses opens what has just been written, for a moment.
function Move-Any($from, $to, $aside) {
    for ($try = 1; ; $try++) {
        try {
            # In one step, so there is no moment without a program.
            if ($aside) { [IO.File]::Replace($from, $to, $aside, $true) }
            elseif ([IO.Directory]::Exists($from)) { [IO.Directory]::Move($from, $to) }
            else { [IO.File]::Move($from, $to) }
            return
        } catch {
            if ($try -ge 6) { throw (Say "$from could not be moved. Is something in it open? ($($_.Exception.InnerException.Message))" "Το $from δεν μετακινήθηκε. Μήπως κάτι μέσα του είναι ανοιχτό; ($($_.Exception.InnerException.Message))") }
            Start-Sleep -Milliseconds 500
        }
    }
}

# ---- Where everything is -------------------------------------------------------------------------

# From the service that is there, whoever made it. The rules without --data-dir are those of src/paths.rs.
function Read-Places {
    $script:Svc = Get-Svc
    $exe = Join-Path $InstallDir $ExeName; $data = ""; $config = ""
    if ($script:Svc) {
        $line = $script:Svc.Path
        if ($line -match '^\s*"([^"]+)"' -or $line -match '^\s*(.+?\.exe)') { $exe = $Matches[1] }
        if ($line -match '--data-dir[ =]+(?:"([^"]+)"|(\S+))') { $data = "$($Matches[1])$($Matches[2])" }
        if ($line -match '--config[ =]+(?:"([^"]+)"|(\S+))') { $config = "$($Matches[1])$($Matches[2])" }
    }
    if (-not $data) { $data = [Environment]::GetEnvironmentVariable("PLAYOUT_TRANSCODE_DATA", "Machine") }
    if (-not $data) {
        $dir = Split-Path $exe
        $under = @($env:ProgramFiles, ${env:ProgramFiles(x86)}, $env:ProgramW6432) | Where-Object { $_ -and "$dir\".StartsWith("$_\", "OrdinalIgnoreCase") }
        # A new one never keeps its data beside the program, wherever that is.
        $data = if ($under -or -not $script:Svc) { Join-Path $env:ProgramData $ServiceName } else { $dir }
    }
    if (-not $config) { $config = Join-Path $data "config.toml" }
    $script:DataDir = $data; $script:ConfigPath = $config
}
function Get-ServicePath { '"{0}" service-run --data-dir "{1}" --config "{2}"' -f (Join-Path $InstallDir $ExeName), $script:DataDir, $script:ConfigPath }

# Only the address: nothing else is read from the settings, and nothing of them is ever shown.
function Get-Url {
    $port = 4353; $address = "127.0.0.1"
    if (Test-Any $script:ConfigPath) {
        $section = ""
        foreach ($line in [IO.File]::ReadAllLines($script:ConfigPath)) {
            if ($line -match '^\s*\[([^\]]+)\]') { $section = $Matches[1].Trim() }
            elseif ($section -eq "server" -and $line -match '^\s*web_port\s*=\s*(\d+)') { $port = $Matches[1] }
            elseif ($section -eq "server" -and $line -match '^\s*bind_address\s*=\s*["'']([^"'']+)["'']') { $address = $Matches[1].Trim().Trim("[]") }
        }
    }
    if ($address -in "0.0.0.0", "::", "localhost") { $address = "127.0.0.1" }
    if ($address.Contains(":")) { $address = "[$address]" }
    "http://${address}:$port"
}
function Get-Health {
    try {
        $r = [Net.WebRequest]::Create("$(Get-Url)/api/health"); $r.Timeout = 3000; $r.Proxy = $null
        $answer = $r.GetResponse()
        try { $h = (New-Object IO.StreamReader $answer.GetResponseStream()).ReadToEnd() | ConvertFrom-Json } finally { $answer.Dispose() }
        if ($h.service -eq $ServiceName) { $h }
    } catch { }
}

# ---- What is running -----------------------------------------------------------------------------

function Get-Busy {
    $programs = @(Get-Programs)
    if ($script:Svc -and $script:Svc.ProcessId) {
        $n = @($programs | Where-Object { $_.Parent -eq $script:Svc.ProcessId -and $_.Name -match '^ff(mpeg|probe)\.exe$' }).Count
        if ($n) { Say "- FFmpeg is working on a file. That file starts again from its beginning afterwards." "- Το FFmpeg δουλεύει ένα αρχείο. Το αρχείο αυτό θα ξαναρχίσει μετά από την αρχή." }
    }
    $health = if ($script:Svc -and $script:Svc.State -ne "Stopped") { Get-Health }
    $air = if ($health) { $health.air_guard }
    $player = $programs | Where-Object { $_.Name -match '^(casparcg|aether|playout_app)' } | Select-Object -First 1
    if ($air -and $air.on_air) { Say "- Aether says that it is on air." "- Ο Aether λέει ότι είναι στον αέρα." }
    elseif ($player -and -not ($air -and $air.heard -and -not $air.contact_lost)) {
        Say "- $($player.Name) is running on this PC, and it is not known if it is on air." "- Σε αυτό το PC τρέχει το $($player.Name), και δεν είναι γνωστό αν είναι στον αέρα."
    }
}
function Assert-Quiet {
    $why = @(Get-Busy)
    if (-not $why) { return }
    if ($Yes) { Log ("Going on, as asked, although:`r`n" + ($why -join "`r`n")); return }
    Stop-With 10 ($why -join "`r`n")
}
# A copy that somebody started by hand holds the database, and the service would not start beside it.
function Assert-NoOther {
    $mine = if ($script:Svc) { $script:Svc.ProcessId } else { 0 }
    $other = Get-Programs | Where-Object { $_.Path -and $_.Id -ne $PID -and $_.Id -ne $mine -and ($mine -eq 0 -or $_.Parent -ne $mine) -and $_.Name -eq $ExeName -and
        $_.Path.StartsWith("$InstallDir\", "OrdinalIgnoreCase") } | Select-Object -First 1
    if ($other) { Stop-With 20 (Say "$($other.Path) was started by hand and is still open (process $($other.Id)). Close it first." "Το $($other.Path) άνοιξε με το χέρι και τρέχει ακόμη (διεργασία $($other.Id)). Κλείσε το πρώτα.") }
}

# ---- Stop and start ------------------------------------------------------------------------------

function Stop-AndWait {
    $svc = Get-Svc
    if (-not $svc) { return $true }
    $id = $svc.ProcessId
    $until = (Get-Date).AddSeconds($StopLimit); $ask = Get-Date
    while ($true) {
        $svc = Get-Svc
        # Its process too: until that is gone, its files and its lock are held.
        if ($svc.State -eq "Stopped" -and -not ($id -and (Get-Process -Id $id -ErrorAction SilentlyContinue))) { return $true }
        if ((Get-Date) -gt $until) { return $false }
        if ($svc.State -ne "Stopped" -and (Get-Date) -ge $ask) { Send-SvcStop; $ask = (Get-Date).AddSeconds(5) }
        if ($svc.ProcessId) { $id = $svc.ProcessId }
        Start-Sleep -Milliseconds 300
    }
}
# Returns why not, or nothing.
function Start-AndWait {
    Send-SvcStart
    $until = (Get-Date).AddSeconds($StartLimit); $down = 0
    while ((Get-Date) -lt $until) {
        Start-Sleep -Milliseconds 500
        if ((Get-Svc).State -eq "Stopped") { if (++$down -ge 4) { return "it stopped by itself. The reason is in $(Join-Path $script:DataDir 'logs') or in the Event Viewer, Application" } ; continue }
        $down = 0
        $h = Get-Health
        if ($h) {
            Log "Version $($h.version) answers at $(Get-Url)"
            if ($h.ingest_error) { Log "It says: $($h.ingest_error)" }
            return
        }
    }
    "it did not answer at $(Get-Url) in $StartLimit seconds"
}

# ---- The files -----------------------------------------------------------------------------------

# Every file with its SHA-256, before anything is stopped: a full disk or a bad download ends here.
function Assert-Whole($dir) {
    $sums = Join-Path $dir "SHA256SUMS.txt"
    $bad = if (-not (Test-Any $sums)) { "SHA256SUMS.txt" } else {
        foreach ($line in [IO.File]::ReadAllLines($sums)) {
            if (-not $line) { continue }
            $sha, $name = $line -split "  ", 2
            $file = Join-Path $dir $name
            if (-not (Test-Any $file) -or (Get-FileHash -LiteralPath $file).Hash -ne $sha) { $name; break }
        }
    }
    if ($bad) { Stop-With 20 (Say "The new files are not whole ($bad). Is the disk full? Nothing was changed." "Τα νέα αρχεία δεν είναι πλήρη ($bad). Μήπως γέμισε ο δίσκος; Δεν άλλαξε τίποτα.") }
}

$OldDir = { Join-Path $InstallDir ".old" }
# The note is there from before the first move until the new version has answered. First where the files
# came from, then a line for each: was there one before (1/0), and its name.
$Note = { Join-Path (& $OldDir) ".moving" }

function Switch-Files($from) {
    $old = & $OldDir
    New-Item -ItemType Directory -Force $InstallDir, $old | Out-Null
    # The program last: whatever starts before that is still the old one, whole.
    $names = @(Get-ChildItem -LiteralPath $from -Force | Sort-Object { $_.Name -eq $ExeName }, Name | ForEach-Object { $_.Name })
    [IO.File]::WriteAllLines((& $Note), [string[]]@($from; $names | ForEach-Object { "$([int](Test-Any (Join-Path $InstallDir $_)))|$_" }))
    foreach ($name in $names) {
        $new = Join-Path $from $name; $here = Join-Path $InstallDir $name; $aside = Join-Path $old $name
        if (-not (Test-Any $here)) { Move-Any $new $here }
        elseif ($name -eq $ExeName) { Move-Any $new $here $aside }
        else { Move-Any $here $aside; Move-Any $new $here }
    }
}
# Can be stopped at any point and run again.
function Undo-Switch {
    $old = & $OldDir
    if (-not (Test-Any (& $Note))) { return }
    $bin = Join-Path $old ".undone"
    Remove-Tree $bin
    New-Item -ItemType Directory $bin | Out-Null
    $from, $lines = [IO.File]::ReadAllLines((& $Note))
    # On the way back to the version before: that one is kept.
    if ((Split-Path $from -Leaf) -eq "previous" -and (Test-Any $from)) { $bin = $from }
    foreach ($line in $lines) {
        $was, $name = $line -split "\|", 2
        $here = Join-Path $InstallDir $name; $aside = Join-Path $old $name
        if ($was -eq "1" -and -not (Test-Any $aside)) { continue }
        if (Test-Any $here) { Move-Any $here (Join-Path $bin $name) }
        if ($was -eq "1") { Move-Any $aside $here }
    }
    Remove-Item -LiteralPath (& $Note)
    try { Remove-Tree $old } catch { Log "$old can be deleted: $_" }
}
function Complete-Switch {
    $old = & $OldDir; $previous = Join-Path $InstallDir "previous"
    if (Test-Any (& $Note)) { Remove-Item -LiteralPath (& $Note) }
    if (-not (Test-Any $old)) { return }
    if (-not (Get-ChildItem -LiteralPath $old -Force)) { Remove-Tree $old; return }
    try { Remove-Tree $previous; Move-Any $old $previous } catch { Log "The version before stays in ${old}: $_" }
}

function Set-Links([bool]$new) {
    foreach ($dir in Get-LinkFolders) {
        $file = Join-Path $dir "PlayoutTranscode.url"
        # One that a person has deleted does not come back.
        if (-not $new -and -not (Test-Any $file)) { continue }
        New-Item -ItemType Directory -Force $dir | Out-Null
        [IO.File]::WriteAllText($file, "[InternetShortcut]`r`nURL=$(Get-Url)`r`n")
    }
}

# ---- The actions ---------------------------------------------------------------------------------

function Install-It($from) {
    if ($Action -eq "Install") { Assert-Whole $from }
    if (-not $from -and -not (Test-Any (Join-Path $InstallDir $ExeName))) { Stop-With 20 "$ExeName is not in $InstallDir" }
    Assert-NoOther
    Assert-Quiet
    $before = $script:Svc
    $ran = $before -and $before.State -ne "Stopped"
    New-Item -ItemType Directory -Force (Join-Path $script:DataDir "logs") | Out-Null
    $script:LogFile = Join-Path $script:DataDir "logs\installer.log"
    Log "$Action in $InstallDir, data in $script:DataDir"

    if ($ran) {
        Log "Stopping the service"
        if (-not (Stop-AndWait)) {
            # It may still stop, later, and then nobody would start it.
            $again = Start-AndWait
            $and = if ($again) { Say "It does not answer either: restart the PC when it can be done." "Ούτε απαντά: κάνε επανεκκίνηση του PC όταν γίνεται." } else { Say "It is running." "Τρέχει κανονικά." }
            Stop-With $(if ($again) { 22 } else { 20 }) (Say "The service did not stop in $StopLimit seconds, so nothing was changed. $and" "Η υπηρεσία δεν σταμάτησε σε $StopLimit δευτερόλεπτα, οπότε δεν άλλαξε τίποτα. $and")
        }
    }
    $made = $false; $moved = $false
    try {
        if (Test-Any (& $Note)) { Log "An earlier upgrade was cut short: its files go back first"; Undo-Switch }
        elseif (Test-Any (& $OldDir)) { Complete-Switch }
        if ($from) { Log "Changing the files"; $moved = $true; Switch-Files $from }
        $path = Get-ServicePath
        if (-not $before) { Grant-DataDir; New-Svc $path; $made = $true }
        elseif ($before.Path -ne $path) { Log "The service starts from $InstallDir now"; Set-SvcPath $path }
        if ($ran -or -not $before) {
            Log "Starting the service"
            $why = Start-AndWait
            if ($why) { throw "The new version did not start: $why" }
        } else { Log "The service was stopped before, and stays stopped" }
        if ($moved) { Complete-Switch }
    } catch {
        $what = $_.Exception.Message
        Log "Not done: $what"
        try {
            if (-not (Stop-AndWait)) { throw "the service does not stop" }
            if ($made) { Remove-Svc }
            elseif ($before -and (Get-Svc).Path -ne $before.Path) { Set-SvcPath $before.Path }
            if ($moved) { Undo-Switch }
            if ($ran) { $why = Start-AndWait; if ($why) { throw $why } }
        } catch {
            Log "And the version before is not back: $_"
            Stop-With 22 (Say "$what`r`n`r`nThe version before did not come back either: $_`r`nRun this again, or see $script:LogFile" "$what`r`n`r`nΔεν γύρισε ούτε η προηγούμενη έκδοση: $_`r`nΤρέξε το ξανά, ή δες το $script:LogFile")
        }
        Log "The version before is back"
        Stop-With 21 (Say "$what`r`n`r`nEverything is as it was before." "$what`r`n`r`nΌλα είναι όπως ήταν πριν.")
    }
    # From here on the new version is in place and works, whatever happens to a shortcut.
    try { Set-Links (-not $before) } catch { Log "No shortcut: $_" }
    $done = if (-not $ran -and $before) { Say "Done. The service was stopped, and stays stopped." "Έγινε. Η υπηρεσία ήταν σταματημένη, και μένει σταματημένη." } else { Say "Done. PlayoutTranscode is at $(Get-Url)" "Έγινε. Το PlayoutTranscode είναι στο $(Get-Url)" }
    if (-not $before) {
        $done += "`r`n`r`n" + (Say "The account of the service, $Account, needs the right to change the media folders:" "Ο λογαριασμός της υπηρεσίας, $Account, θέλει δικαίωμα αλλαγής στους φακέλους των media:") +
            "`r`nicacls `"<folder>`" /grant `"${Account}:(OI)(CI)M`" /T"
    }
    $done
}

function Uninstall-It {
    # Of another folder, if there are two: that one stays.
    if ($script:Svc -and $script:Svc.Path.TrimStart('"', " ") -notlike "$([WildcardPattern]::Escape($InstallDir))\*") { $script:Svc = $null }
    Assert-NoOther
    if ($script:Svc) {
        Assert-Quiet
        if ((Test-Any (Join-Path $script:DataDir "logs"))) { $script:LogFile = Join-Path $script:DataDir "logs\installer.log" }
        Log "Removing the service"
        if (-not (Stop-AndWait)) { Stop-With 20 (Say "The service did not stop in $StopLimit seconds, so nothing was removed." "Η υπηρεσία δεν σταμάτησε σε $StopLimit δευτερόλεπτα, οπότε δεν αφαιρέθηκε τίποτα.") }
        Remove-Svc
        foreach ($dir in Get-LinkFolders) { $f = Join-Path $dir "PlayoutTranscode.url"; if (Test-Any $f) { Remove-Item -LiteralPath $f } }
    }
    # Only what this program has put there. The folder can hold other things, and its own data too.
    $names = @("SHA256SUMS.txt", "install.ps1", $ExeName)
    $sums = Join-Path $InstallDir "SHA256SUMS.txt"
    if (Test-Any $sums) { $names += [IO.File]::ReadAllLines($sums) | Where-Object { $_ } | ForEach-Object { ($_ -split "  ", 2)[1] } }
    $dirs = New-Object System.Collections.Generic.HashSet[string]
    foreach ($name in $names) {
        $file = Join-Path $InstallDir $name
        if (Test-Any $file) { Remove-Item -LiteralPath $file -Force }
        for ($d = Split-Path $name; $d; $d = Split-Path $d) { [void]$dirs.Add($d) }
    }
    foreach ($d in $dirs | Sort-Object Length -Descending) {
        $d = Join-Path $InstallDir $d
        if ((Test-Any $d) -and -not (Get-ChildItem -LiteralPath $d -Force)) { Remove-Item -LiteralPath $d }
    }
    foreach ($d in ".old", ".new", "previous") { Remove-Tree (Join-Path $InstallDir $d) }
    Log "Removed"
    Say "PlayoutTranscode was removed. The settings and the database are still in $script:DataDir, and the media where they were." "Το PlayoutTranscode αφαιρέθηκε. Οι ρυθμίσεις και η βάση είναι ακόμη στο $script:DataDir, και τα media εκεί που ήταν."
}

# Returns the exit code. The last message is in $script:Text.
function Invoke-Action {
    $code = 0; $script:LogFile = ""
    $one = New-Object Threading.Mutex $false, $OnlyOne
    try {
        $script:InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd("\")
        $mine = try { $one.WaitOne(0) } catch [Threading.AbandonedMutexException] { $true }
        if (-not $mine) { Stop-With 20 (Say "Another installation is running." "Τρέχει ήδη μια εγκατάσταση.") }
        Read-Places
        $said = switch ($Action) {
            "Check" { Assert-NoOther; Assert-Quiet }
            "Register" { Install-It "" }
            "Install" { if (-not $From) { throw "-From is missing" }; Install-It ([IO.Path]::GetFullPath($From).TrimEnd("\")) }
            "Previous" {
                $back = Join-Path $InstallDir "previous"
                if (-not (Test-Any (Join-Path $back $ExeName))) { Stop-With 20 (Say "There is no version before this one in $back" "Δεν υπάρχει προηγούμενη έκδοση στο $back") }
                Install-It $back
            }
            "Uninstall" { Uninstall-It }
        }
    } catch {
        $code = $_.Exception.Data["code"]; $said = $_.Exception.Message
        if (-not $code) { $code = 20; Log ($_ | Out-String) }
    } finally { if ($mine) { $one.ReleaseMutex() }; $one.Dispose() }
    $script:Text = @($said) -join "`r`n"
    $code
}

if ($Action -eq "None") { return }
$code = Invoke-Action
if ($Text) { Write-Host $Text }
if ($Report) { [IO.File]::WriteAllText($Report, $Text, [Text.Encoding]::Unicode) }
exit $code
