<#
.SYNOPSIS
    The installation, tried on this PC without installing anything.

.DESCRIPTION
    install.ps1 with the few functions that touch Windows (the service, the list of programs, the
    shortcuts) replaced by stand-ins. The program itself is real: it runs from a temporary folder, with
    its own data, on the port of -Port. No rights of an administrator are needed and nothing is left.

.PARAMETER Payload
    What the build has put together. `dist\installer` if not given.

.PARAMETER Baseline
    A folder with version 1.0.0 (exe, web-ui, Requirements). Tries the way from it, and back, too.

.PARAMETER Part
    Only one of the three parts. Without it all of them run, beside each other, on three ports from -Port.
#>
[CmdletBinding()]
param([string]$Payload = "", [string]$Baseline = "", [int]$Port = 4373, [ValidateRange(0, 3)][int]$Part = 0)
$ErrorActionPreference = "Stop"
$repo = Split-Path -Parent $PSScriptRoot
if (-not $Payload) { $Payload = Join-Path $repo "dist\installer" }
$Payload = (Resolve-Path -LiteralPath $Payload).ProviderPath
if (-not $Part) {
    $all = 1..3 | ForEach-Object {
        $out = [IO.Path]::GetTempFileName()
        $line = "-NoProfile -ExecutionPolicy Bypass -File `"$PSCommandPath`" -Payload `"$Payload`" -Port $($Port + $_ - 1) -Part $_"
        if ($Baseline) { $line += " -Baseline `"$Baseline`"" }
        $p = Start-Process powershell.exe $line -NoNewWindow -PassThru -RedirectStandardOutput $out
        [void]$p.Handle      # or the exit code is lost
        @{ Out = $out; Process = $p }
    }
    $bad = 0
    foreach ($one in $all) {
        $one.Process.WaitForExit()
        Get-Content -LiteralPath $one.Out
        Remove-Item -LiteralPath $one.Out
        if ($one.Process.ExitCode -ne 0) { $bad++ }
    }
    if ($bad) { throw "$bad of 3 parts failed" }
    return
}
. (Join-Path $repo "installer\install.ps1") -Action None
$OnlyOne += "Test$Port"

# ---- The stand-ins -------------------------------------------------------------------------------

$fake = $null       # the service: Path, Process, Stuck, Silent, Crashed, Slow (seconds to stop), StopAt
$source = $false    # of the Event Log
$reason = ""        # what the service has written there
$others = @()       # programs that are said to run
$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name    # the account of the service
function Get-Svc {
    if (-not $fake) { return }
    if ($fake.StopAt -and (Get-Date) -gt $fake.StopAt) { $fake.StopAt = $null; $fake.Process.Kill(); $fake.Process.WaitForExit() }
    $alive = $fake.Process -and -not $fake.Process.HasExited
    @{ State = $(if ($fake.StopAt) { "Stop Pending" } elseif ($alive -or $fake.Silent) { "Running" } else { "Stopped" }); ProcessId = $(if ($alive) { $fake.Process.Id } else { 0 }); Path = $fake.Path; Account = $me; Crashed = $fake.Crashed -and -not $alive }
}
function Send-SvcStop { if (-not $fake.Stuck -and $fake.Process -and -not $fake.Process.HasExited) { $fake.Process.Kill(); $fake.Process.WaitForExit() } }
function Send-SvcStart {
    $now = Get-Svc
    if ($now.State -ne "Stopped") { return }
    if ($fake.Path -notmatch '^"([^"]+)" service-run (.*)$') { throw "a service that Windows could not start: $($fake.Path)" }
    $exe = $Matches[1]; $rest = $Matches[2]
    if ($rest -notmatch '^(--data-dir "[^"]+") (--config "[^"]+")$') { throw "not the settings of a service: $rest" }
    $script:fake.Process = Start-Process -FilePath $exe -ArgumentList "$($Matches[1]) run $($Matches[2])" -WindowStyle Hidden -PassThru
}
function New-Svc($path) { $script:fake = @{ Path = $path } }
function Set-SvcPath($path) { $script:fake.Path = $path }
function Remove-Svc { $script:fake = $null }
function Get-Programs { $others }
function Grant-DataDir { }
function Get-LinkFolders { (Join-Path $root "desktop"), (Join-Path $root "menu") }
function Add-EventSource { $script:source = $true }
function Remove-EventSource { $script:source = $false }
function Get-Reason($since) { if ($reason) { $reason } }
# The word that makes the service forget its secrets. $fake.Forget: how that goes.
$words = 0
function Send-SvcForget {
    $script:words++
    if ($fake.Forget -eq "silent") { $script:fake.Process = Start-Process ping.exe "-n 60 127.0.0.1" -WindowStyle Hidden -PassThru }
    @{ HasExited = $true; ExitCode = $(if ($fake.Forget -eq "disabled") { 1058 } else { 0 }) }
}
function Get-ForgetAnswer($since) { if ($fake.Forget -eq "failed") { "forget-secrets: failed. x" } elseif ($fake.Forget -notin "silent", "disabled", "died") { "forget-secrets: done" } }
function Write-Host { }

# ---- Tools of the tests --------------------------------------------------------------------------

$root = Join-Path ([IO.Path]::GetTempPath()) ("Εγκατάσταση με κενά " + [Guid]::NewGuid().ToString("N").Substring(0, 6))
$passed = 0; $failed = @()
function Is($what, $got, $want) {
    if ("$got" -ceq "$want") { $script:passed++ } else { $script:failed += "${case}: $what is '$got' and not '$want'. The last thing it said: $Text"; Out-Host -InputObject "   FAIL  $($failed[-1])" }
}
function Case($name) { $script:case = $name; Out-Host -InputObject "== $name" }
function Run($what, $from = "", [switch]$Yes, [switch]$Purge) {
    $script:Action = $what; $script:From = $from; $script:Yes = $Yes; $script:Purge = $Purge
    $script:InstallDir = $app
    Invoke-Action
}
# A version is the real program with another page, and one byte more at the end of the exe.
function New-Version($name, $exe = (Join-Path $Payload "PlayoutTranscode.exe")) {
    $dir = Join-Path $root "new $name"
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    New-Item -ItemType Directory "$dir\web-ui\dist\assets", "$dir\Requirements\ffmpeg\bin" | Out-Null
    [IO.File]::Copy($exe, "$dir\PlayoutTranscode.exe")
    $s = [IO.File]::OpenWrite("$dir\PlayoutTranscode.exe"); $s.Position = $s.Length; $s.WriteByte([byte][char]$name[0]); $s.Dispose()
    foreach ($f in "web-ui\dist\index.html", "web-ui\dist\assets\$name.js", "Requirements\ffmpeg\bin\ffmpeg.txt", "LICENSE") { Set-Content -LiteralPath "$dir\$f" $name }
    Copy-Item -LiteralPath (Join-Path $repo "installer\install.ps1") $dir
    $sums = Get-ChildItem -LiteralPath $dir -Recurse -File | ForEach-Object { "$((Get-FileHash -LiteralPath $_.FullName).Hash.ToLower())  $($_.FullName.Substring($dir.Length + 1))" }
    [IO.File]::WriteAllLines("$dir\SHA256SUMS.txt", [string[]]$sums)
    $dir
}
# Which version every part of a folder is of. One letter if it is whole.
function Get-Parts($dir) {
    if (-not (Test-Path -LiteralPath "$dir\PlayoutTranscode.exe")) { return "none" }
    $s = New-Object IO.FileStream "$dir\PlayoutTranscode.exe", "Open", "Read", "ReadWrite, Delete"
    $s.Position = $s.Length - 1; $letters = @([char]$s.ReadByte()); $s.Dispose()
    $letters += foreach ($f in "web-ui\dist\index.html", "Requirements\ffmpeg\bin\ffmpeg.txt", "LICENSE") { if (Test-Path -LiteralPath "$dir\$f") { (Get-Content -LiteralPath "$dir\$f")[0] } else { "-" } }
    $letters += Get-ChildItem -LiteralPath "$dir\web-ui\dist\assets" | ForEach-Object { $_.Name[0] }
    ($letters | Select-Object -Unique) -join ""
}
function Get-Data { ((Get-FileHash -LiteralPath "$data\config.toml").Hash, (Test-Path -LiteralPath "$data\media_assets.db")) -join " " }
function Assert-Up($version) {
    Is "the version on disk" (Get-Parts $app) $version
    Is "the service" (Get-Svc).State "Running"
    Is "the answer of the service" (Get-Health).service "PlayoutTranscode"
    Is "leftovers" ((".old", ".new") | Where-Object { Test-Path -LiteralPath "$app\$_" }) ""
}

$realPlaces = ${function:Read-Places}
$realMove = ${function:Move-Any}
# The port and the data of the test, as nothing says them on a new PC.
function Install-New($version) {
    [IO.File]::WriteAllText("$data\config.toml", "version = 1`r`ninitialized = false`r`n`r`n[paths]`r`nwatch_folder = '$root\watch'`r`ntarget_folder = '$root\target'`r`n`r`n[server]`r`nweb_port = $Port # θύρα`r`nbind_address = `"127.0.0.1`"`r`napi_token = `"not-to-be-seen-0123456789abcdef`"`r`n")
    function script:Read-Places { & $realPlaces; if (-not $script:Svc) { $script:DataDir = $data; $script:ConfigPath = "$data\config.toml" } }
    Is "exit code" (Run "Install" $version) 0
    ${function:script:Read-Places} = $realPlaces
}
$StopLimit = 20; $StartLimit = 60; $ForgetLimit = 3
$app = Join-Path $root "Program Files\Πρόγραμμα"
$data = Join-Path $root "Δεδομένα σταθμού"
$env:ProgramData = Join-Path $root "ProgramData"
try {
    New-Item -ItemType Directory $data, $env:ProgramData, "$root\watch", "$root\target" | Out-Null
    $a = New-Version "a"

    Case "a new PC"
    Install-New $a
    Assert-Up "a"
    Is "the service line" $fake.Path "`"$app\PlayoutTranscode.exe`" service-run --data-dir `"$data`" --config `"$data\config.toml`""
    Is "shortcuts" @(Get-ChildItem -LiteralPath "$root\desktop", "$root\menu").Count 2
    Is "source in the Event Log" $source $true
    Is "the address" ([IO.File]::ReadAllText("$root\desktop\PlayoutTranscode.url") -match "URL=http://127\.0\.0\.1:$Port\r") $true
    $was = Get-Data

    if ($Part -eq 1) {
    Case "an upgrade"
    Set-Content -LiteralPath "$app\notes of a person.txt" "x"
    Remove-Item -LiteralPath "$root\desktop\PlayoutTranscode.url"
    $id = $fake.Process.Id
    Is "exit code" (Run "Install" (New-Version "b")) 0
    Assert-Up "b"
    Is "started again" ($fake.Process.Id -ne $id) $true
    Is "the version before" (Get-Parts "$app\previous") "a"
    Is "settings and database" (Get-Data) $was
    Is "a file of somebody else" (Test-Path -LiteralPath "$app\notes of a person.txt") $true
    Is "a deleted shortcut" (Test-Path -LiteralPath "$root\desktop\PlayoutTranscode.url") $false

    $copy = @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*" | Sort-Object Name -Descending)
    # The first is of the settings that were there before the first installation.
    Is "copies of the data" $copy.Count 2
    Is "the database in the copy" ((Get-Item -LiteralPath "$($copy[0].FullName)\media_assets.db").Length -gt 10000) $true
    $settings = [IO.File]::ReadAllText("$($copy[0].FullName)\config.toml")
    Is "the settings in the copy" ($settings.Contains("web_port = $Port") -and $settings.Contains('api_token = ""')) $true
    Is "the token in the copy" $settings.Contains("not-to-be-seen") $false

    Case "the last change is still in the -wal, and the copy alone has it"
    Add-Type 'using System; using System.Runtime.InteropServices; public static class Db {
        const string D = "winsqlite3.dll"; // of Windows
        [DllImport(D, CharSet = CharSet.Unicode)] static extern int sqlite3_open16(string file, out IntPtr db);
        [DllImport(D, CharSet = CharSet.Unicode)] static extern int sqlite3_prepare16_v2(IntPtr db, string sql, int bytes, out IntPtr st, IntPtr tail);
        [DllImport(D)] static extern int sqlite3_step(IntPtr st);
        [DllImport(D)] static extern IntPtr sqlite3_column_text16(IntPtr st, int column);
        [DllImport(D)] static extern int sqlite3_finalize(IntPtr st);
        [DllImport(D)] static extern int sqlite3_close(IntPtr db);
        public static string One(string file, string sql) {
            IntPtr db, st; string r = null;
            if (sqlite3_open16(file, out db) != 0) throw new Exception("open " + file);
            if (sqlite3_prepare16_v2(db, sql, -1, out st, IntPtr.Zero) != 0) { sqlite3_close(db); throw new Exception("prepare " + sql); }
            if (sqlite3_step(st) == 100) r = Marshal.PtrToStringUni(sqlite3_column_text16(st, 0));
            sqlite3_finalize(st); sqlite3_close(db); return r;
        }
    }'
    [void](Invoke-RestMethod "$(Get-Url)/api/folders/colors" -Method Put -UseBasicParsing -ContentType "application/json" -Headers @{ Authorization = "Bearer not-to-be-seen-0123456789abcdef"; "X-Aether-Client" = "test" } -Body '{"virtual_folder":"/last","color":"#123456"}')
    # The program is cut off, as always here, and does not put its -wal away.
    $realBackup = ${function:Backup-Data}
    function Backup-Data { $script:wal = (Get-Item -LiteralPath "$data\media_assets.db-wal").Length; & $realBackup }
    Is "exit code" (Run "Install" (New-Version "a")) 0
    ${function:Backup-Data} = $realBackup
    Is "something was in the -wal" ($wal -gt 0) $true
    $last = @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*" | Sort-Object Name -Descending)[0].FullName
    $colour = "SELECT color FROM virtual_folder_colors WHERE virtual_folder = '/last'"
    New-Item -ItemType Directory "$root\half", "$root\alone" | Out-Null
    Copy-Item -LiteralPath "$last\media_assets.db" "$root\half"
    Is "the change without the -wal" ([Db]::One("$root\half\media_assets.db", $colour)) ""
    Copy-Item -Path "$last\media_assets.db*" "$root\alone"
    Is "the change in the copy" ([Db]::One("$root\alone\media_assets.db", $colour)) "#123456"
    Is "the copy is a whole database" ([Db]::One("$root\alone\media_assets.db", "PRAGMA integrity_check")) "ok"
    Is "exit code" (Run "Install" (New-Version "b")) 0
    Assert-Up "b"

    Case "back to the version before, and forth"
    Is "exit code" (Run "Previous") 0
    Assert-Up "a"
    Is "exit code" (Run "Previous") 0
    Assert-Up "b"
    Is "the version before" (Get-Parts "$app\previous") "a"

    Case "back to a version whose install.ps1 knows no way back, such as 1.0.0"
    # The same command again and again, from the same place.
    $new4 = [IO.File]::ReadAllText((Join-Path $repo "installer\install.ps1"))
    function Get-Script { $t = [IO.File]::ReadAllText("$app\install.ps1"); if ($t -ceq $new4) { "ours" } else { $t } }
    [IO.File]::WriteAllText("$app\previous\install.ps1", "# of 1.0.0")
    foreach ($to in "a", "b", "a", "b") {
        Is "to $to, exit code" (Run "Previous") 0
        Assert-Up $to
        Is "the install.ps1 that is there" (Get-Script) "ours"
    }
    Is "its own is kept" ([IO.File]::ReadAllText("$app\install.ps1.before")) "# of 1.0.0"
    # It cannot be changed: that is known before anything stops.
    [IO.File]::WriteAllText("$app\previous\install.ps1", "# of 1.0.0"); $MoveTries = 2; $id = $fake.Process.Id
    $held = [IO.File]::Open("$app\previous\install.ps1", "Open", "Read", "Read")
    Is "it is held open, exit code" (Run "Previous") 20
    $held.Dispose(); $MoveTries = 30
    Is "the same program still runs" $fake.Process.Id $id
    # The PC went down in the middle of it.
    Send-SvcStop
    $script:left = 5
    function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
    try { Switch-Files "$app\previous" } catch { }
    ${function:Move-Any} = $realMove
    Is "it was cut in the middle" (Test-Path -LiteralPath "$app\.old\.moving") $true
    Send-SvcStart
    Is "after that, exit code" (Run "Previous") 0
    Assert-Up "a"
    Is "the install.ps1 that is there" (Get-Script) "ours"
    Is "and forth, exit code" (Run "Previous") 0
    Assert-Up "b"
    # An upgrade that fails leaves the old version there, and somebody may try the command then.
    [IO.File]::WriteAllText("$app\install.ps1", "# of 1.0.0")
    Is "an upgrade that fails, exit code" (Run "Install" (New-Version "e" "$env:WINDIR\System32\where.exe")) 21
    Assert-Up "b"
    Is "the install.ps1 that is there" (Get-Script) "ours"
    Is "the version before" (Get-Parts "$app\previous") "a"
    # Neither the old nor the new version comes up, and a person has to look.
    [IO.File]::WriteAllText("$app\install.ps1", "# of 1.0.0")
    $realUndo = ${function:Undo-Switch}; function Undo-Switch { & $realUndo; throw "something else is wrong" }
    Is "and nothing comes back, exit code" (Run "Install" (New-Version "e" "$env:WINDIR\System32\where.exe")) 22
    ${function:Undo-Switch} = $realUndo
    Is "the install.ps1 that is there" (Get-Script) "ours"
    Send-SvcStart
    # The first upgrade from 1.0.0, cut short by an installer that did not know this, and no version before.
    $away = "$root\version a"; Move-Item -LiteralPath "$app\previous" $away
    foreach ($moves in 5, 100) {
        Send-SvcStop
        [IO.File]::WriteAllText("$app\install.ps1", "# of 1.0.0")
        $script:left = $moves
        function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
        try { Switch-Files (New-Version "f") } catch { }
        ${function:Move-Any} = $realMove
        Send-SvcStart
        Is "cut after $moves moves, exit code" (Run "Previous") 0
        Assert-Up "b"
        Is "the install.ps1 that is there" (Get-Script) "ours"
        Is "again, exit code" (Run "Previous") 20
        Assert-Up "b"
    }
    Move-Item -LiteralPath $away "$app\previous"
    # Cut short in a folder that had nothing: undone, there is no program in it, and the service is not of there.
    $here = $app; $line = $fake.Path; $app = Join-Path $root "Program Files\another"; $InstallDir = $app
    Switch-Files (New-Version "f")
    Is "in another folder, exit code" (Run "Previous") 21
    Is "it says why" ($Text -match "There is no version in") $true
    Is "a program there" (Test-Path -LiteralPath "$app\PlayoutTranscode.exe") $false
    Is "the service line" $fake.Path $line
    $app = $here
    Assert-Up "b"

    Case "a move into another folder is cut short when the service starts from there already"
    $line = $fake.Path; $there = Join-Path $root "Program Files\another"
    function Move-There($version) {
        # As far as the last step but one: the new version has not answered yet. Then the PC comes up again.
        Send-SvcStop
        $script:app = $there; $script:InstallDir = $there
        Read-Places
        Switch-Files (New-Version $version)
        Set-SvcPath (Get-ServicePath)
        Send-SvcStart
    }
    Move-There "f"
    Is "it runs from there" ($fake.Path.StartsWith("`"$there\")) $true
    Is "back, exit code" (Run "Previous") 21
    Is "it says from where it runs" $Text.Contains("starts from $here again") $true
    Is "the service line" $fake.Path $line
    Is "a program there" (Test-Path -LiteralPath "$there\PlayoutTranscode.exe") $false
    $app = $here; Assert-Up "b"
    # Down once more while the files there go: at every moment the service has a program to start.
    Move-There "f"; Send-SvcStop; Read-Places
    function Undo-Switch { throw "cut" }
    try { Undo-Place; Undo-Switch } catch { }
    ${function:Undo-Switch} = $realUndo
    Is "cut again, the service line" $fake.Path $line
    Send-SvcStart
    Is "and once more, exit code" (Run "Previous") 21
    $app = $here; Assert-Up "b"
    # The installation again instead: one that does not start, and one that does.
    Move-There "f"
    Is "again with one that does not start, exit code" (Run "Install" (New-Version "e" "$env:WINDIR\System32\where.exe")) 21
    Is "the service line" $fake.Path $line
    $app = $here; Assert-Up "b"
    Move-There "f"
    Is "again, exit code" (Run "Install" (New-Version "f")) 0
    Assert-Up "f"
    Is "it runs from there" ($fake.Path.StartsWith("`"$there\")) $true
    # The old folder is gone, or an older installer has made the note and does not say it.
    foreach ($how in "gone", "not said") {
        Send-SvcStop; Remove-Tree $there; $fake.Path = $line
        Move-There "f"
        if ($how -eq "gone") { Rename-Item -LiteralPath $here "away" } else { $n = "$there\.old\.moving"; [IO.File]::WriteAllText($n, ([IO.File]::ReadAllText($n) -replace "S\|[^`n]*`n", "")) }
        Is "the old one is $how, exit code" (Run "Previous") 21
        Assert-Up "f"
        if ($how -eq "gone") { Rename-Item -LiteralPath (Join-Path (Split-Path $here) "away") (Split-Path $here -Leaf) }
    }
    Send-SvcStop; Remove-Tree $there
    $app = $here; $InstallDir = $here; $fake.Path = $line; Send-SvcStart; [void](Resume-AfterStop)
    Assert-Up "b"

    # Read-only, both of them.
    [IO.File]::WriteAllText("$app\previous\install.ps1", "# of 1.0.0"); [IO.File]::WriteAllText("$app\previous\install.ps1.new", "half")
    "", ".new" | ForEach-Object { (Get-Item -LiteralPath "$app\previous\install.ps1$_").IsReadOnly = $true }
    Is "read-only, exit code" (Run "Previous") 0
    Is "the install.ps1 that is there" (Get-Script) "ours"
    Is "and forth, exit code" (Run "Previous") 0
    Assert-Up "b"
    # As a person runs it, the file itself changes places while it works.
    New-Item -ItemType Directory "$root\itself", "$root\other" | Out-Null
    [IO.File]::WriteAllText("$root\itself\install.ps1", $new4, (New-Object Text.UTF8Encoding $true))
    foreach ($f in "install.ps1", "PlayoutTranscode.exe") { [IO.File]::WriteAllText("$root\other\$f", "# of 1.0.0") }
    & {
        . "$root\itself\install.ps1" -Action None
        [IO.File]::WriteAllText("$root\itself\install.ps1", "# of 1.0.0")
        Add-WayBack "$root\other"
    }
    Is "what it gives is what it was" ([IO.File]::ReadAllText("$root\other\install.ps1") -ceq $new4) $true

    Case "an encode is running, or the channel may be on air"
    $c = New-Version "c"; $id = $fake.Process.Id
    foreach ($what in @{ Id = 1; Parent = $id; Name = "ffmpeg.exe" }, @{ Id = 1; Parent = 1; Name = "casparcg.exe" }, @{ Id = 1; Parent = 1; Name = "Aether.exe" }) {
        $others = @($what)
        foreach ($action in "Check", "Install", "Previous", "Uninstall") { Is "$action beside $($what.Name)" (Run $action $c) 10 }
        Is "said" ($Text -match "ffmpeg|$([regex]::Escape($what.Name))") $true
    }
    Is "the same program still runs" $fake.Process.Id $id
    Assert-Up "b"
    $realHealth = ${function:Get-Health}
    $others = @(@{ Id = 1; Parent = 1; Name = "casparcg.exe" })
    # As src/air_guard.rs says it. "Off air" once, and never heard again: contact_lost stays false. The last is of a version before off_air_now.
    foreach ($air in @{ on_air = $true; heard = $true; off_air_now = $false; code = 10 }, @{ on_air = $false; heard = $true; off_air_now = $true; code = 0 },
        @{ on_air = $null; heard = $false; off_air_now = $false; code = 10 }, @{ on_air = $false; heard = $true; contact_lost = $false; off_air_now = $false; code = 10 }, @{ on_air = $false; heard = $true; code = 10 }) {
        function Get-Health { [pscustomobject]@{ service = "PlayoutTranscode"; version = "x"; air_guard = [pscustomobject]$air } }
        Is "with Aether saying $($air.on_air), heard $($air.heard), off air now $($air.off_air_now)" (Run "Check") $air.code
    }
    # The window: a yes to an encode is not a yes to the channel, which came on air while the files were copied.
    $Asked = "$root\asked.txt"
    $encode = @{ Id = 1; Parent = $id; Name = "ffmpeg.exe" }; $others = @($encode)
    $air = @{ on_air = $false; off_air_now = $true }
    function Get-Health { [pscustomobject]@{ service = "PlayoutTranscode"; version = "x"; air_guard = [pscustomobject]$air } }
    Is "an encode, the first time" (Run "Check") 10
    Is "after the yes" (Run "Check") 0
    $air = @{ on_air = $true; off_air_now = $false }
    Is "on air since then" (Run "Install" $c) 10
    Is "said" ($Text -match "on air") $true
    Is "the same program still runs" $fake.Process.Id $id
    $others = @(); Is "after the yes to that" (Run "Check") 0
    $air = @{ on_air = $false; off_air_now = $true }; Is "off air" (Run "Check") 0
    $air = @{ on_air = $true; off_air_now = $false }; Is "on air again" (Run "Check") 10
    $others = @($encode); Is "with /YES for everything" (Run "Check" -Yes) 0
    $Asked = ""; $others = @(@{ Id = 1; Parent = 1; Name = "casparcg.exe" })
    ${function:Get-Health} = $realHealth
    Is "with a clear yes" (Run "Install" $c -Yes) 0
    Assert-Up "c"
    $others = @(@{ Id = 1; Parent = 1; Name = "PlayoutTranscode.exe"; Path = "$app\PlayoutTranscode.exe" })
    Is "one started by hand, with yes" (Run "Install" $a -Yes) 20
    $others = @()
    Assert-Up "c"

    $realOwners = ${function:Get-PortOwners}
    function Get-PortOwners { throw "the query failed" }
    Is "Windows does not say who listens" (Get-Health).service "PlayoutTranscode"
    function Get-PortOwners { }
    Is "nobody listens" ($null -eq (Get-Health)) $true
    ${function:Get-PortOwners} = $realOwners

    Case "the service had just crashed"
    $fake.Process.Kill(); $fake.Process.WaitForExit(); $fake.Crashed = $true
    # Windows starts it again in the middle of the copy.
    $realCopy = ${function:Copy-Any}; $before = @(Get-ChildItem -LiteralPath "$data\backups").Count
    function Copy-Any($from, $to) { Send-SvcStart; for ($i = 0; $i -lt 60 -and -not (Get-Health); $i++) { Start-Sleep -Milliseconds 250 }; & $realCopy $from $to }
    Is "started during the copy, exit code" (Run "Install" (New-Version "e")) 21
    ${function:Copy-Any} = $realCopy
    Is "copies" @(Get-ChildItem -LiteralPath "$data\backups").Count $before
    for ($i = 0; $i -lt 60 -and -not (Get-Health); $i++) { Start-Sleep -Milliseconds 250 }
    Assert-Up "c"
    $fake.Process.Kill(); $fake.Process.WaitForExit()
    Is "exit code" (Run "Install" (New-Version "e")) 0
    Assert-Up "e"
    $fake.Process.Kill(); $fake.Process.WaitForExit()
    $realRoom = ${function:Assert-RoomForCopy}
    function Assert-RoomForCopy { & $realRoom; Send-SvcStart; for ($i = 0; $i -lt 60 -and -not (Get-Health); $i++) { Start-Sleep -Milliseconds 250 } }
    Is "started just before the copy, exit code" (Run "Install" (New-Version "j")) 0
    ${function:Assert-RoomForCopy} = $realRoom
    Assert-Up "j"
    # It wrote, put its -wal away, wrote again and fell, all between two files of the copy.
    Send-SvcStop
    foreach ($f in "media_assets.db", "media_assets.db-wal") { [IO.File]::Copy("$data\$f", "$root\$f") }
    function Copy-Any($from, $to) { & $realCopy $from $to; if ($from -like "*-wal") { [IO.File]::AppendAllText("$data\media_assets.db", "x") } }
    Is "a database that changed after its copy" $(try { Backup-Data; "taken" } catch { "refused" }) "refused"
    ${function:Copy-Any} = $realCopy
    foreach ($f in "media_assets.db", "media_assets.db-wal") { [IO.File]::Copy("$root\$f", "$data\$f", $true) }
    Send-SvcStart; for ($i = 0; $i -lt 60 -and -not (Get-Health); $i++) { Start-Sleep -Milliseconds 250 }
    $fake.Crashed = $false

    Case "the service was stopped"
    Send-SvcStop
    foreach ($day in 1..7) { New-Item -ItemType Directory "$data\backups\upgrade-2020010$day-120000" | Out-Null }
    New-Item -ItemType Directory "$data\backups\upgrade-20200109-120000.part", "$data\backups\of a person" | Out-Null
    Set-Content -LiteralPath "$data\backups\media_assets-2020-01-01.db" "x"
    Is "exit code" (Run "Install" (New-Version "f")) 0
    Is "still stopped" (Get-Svc).State "Stopped"
    $copies = @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*" | Sort-Object Name | ForEach-Object { $_.Name })
    Is "copies that are kept" $copies.Count 5
    Is "the new one is one of them" ($copies[-1] -gt "upgrade-2026") $true
    # The clock was ahead, and is right again.
    foreach ($day in 1..6) { New-Item -ItemType Directory "$data\backups\upgrade-2091010$day-120000" | Out-Null }
    Backup-Data
    Is "the new one, by a clock that went back" @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-$(Get-Date -Format yyyyMMdd)-*").Count 1
    Is "copies" @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*").Count 5
    Remove-Item -Path "$data\backups\upgrade-2091*" -Recurse

    Case "as a person runs it, with the action alone"
    # Check changes nothing. 10: something is running on this PC that it would ask about.
    Copy-Item -LiteralPath (Join-Path $repo "installer\install.ps1") "$root\install.ps1"
    $said = & powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$root\install.ps1" -Action Check 2>&1 | Out-String
    Is "exit code ($said)" ($LASTEXITCODE -in 0, 10) $true

    Case "who can read the settings"
    $keepData = $script:DataDir; $keepConfig = $script:ConfigPath
    # Whether the rights of a file or folder let every user read it.
    function Test-Open($path) { [bool]((Get-Rights $path).GetAccessRules($true, $true, $Sid) | Where-Object { $_.IdentityReference.Value -match $Everybody -and ($_.FileSystemRights -band 1) }) }
    function Get-Open($dir) { (Get-ChildItem -LiteralPath $dir -Recurse -File -Force | Where-Object { Test-Open $_.FullName } | ForEach-Object { $_.Name } | Sort-Object) -join " " }
    function Test-Mine($path) { [bool]((Get-Rights $path).GetAccessRules($true, $true, $Sid) | Where-Object { $_.IdentityReference -eq (Get-Sid $me) -and ($_.FileSystemRights -band 0x301BF) -eq 0x301BF }) }
    function New-Settings($dir) {
        New-Item -ItemType Directory "$dir\logs", "$dir\films" -Force | Out-Null
        foreach ($f in "config.toml", "config.toml.tmp", "config.20261225-201500.bak.toml", "media_assets.db", "logs\a.log", "films\a.mxf") { [IO.File]::WriteAllText("$dir\$f", $f) }
        $script:DataDir = $dir; $script:ConfigPath = "$dir\config.toml"
        $script:LogFile = "$root\rights.log"; Remove-Item -LiteralPath $LogFile -ErrorAction SilentlyContinue
    }
    # As Windows has made C:\ProgramData.
    New-Item -ItemType Directory $env:ProgramData -Force | Out-Null
    & icacls.exe $env:ProgramData /grant "*S-1-5-32-545:(OI)(CI)RX" "*S-1-5-32-545:(CI)(WD,AD)" "*S-1-5-32-544:(OI)(CI)F" | Out-Null
    $own = Join-Path $env:ProgramData "PlayoutTranscode"
    New-Settings $own
    Is "open before" (Get-Open $own) "a.log a.mxf config.20261225-201500.bak.toml config.toml config.toml.tmp media_assets.db"
    $before = (Get-Rights "$own\films").GetAccessRules($true, $true, $Sid).Count
    # From the setup the current folder is one of NSIS, with a System.dll that is not the one of .NET.
    $where = [Environment]::CurrentDirectory
    New-Item -ItemType Directory "$root\of the setup" | Out-Null; [IO.File]::WriteAllText("$root\of the setup\System.dll", "x")
    [Environment]::CurrentDirectory = "$root\of the setup"
    Is "nothing is compiled yet" ([bool]("PlayoutTranscode.Paths" -as [type])) $false
    Is "Windows says where a folder is, also from the setup" $(try { [bool](Get-RealPath $own) } catch { "$_" }) $true
    Is "the current folder" ([Environment]::CurrentDirectory) "$root\of the setup"
    [Environment]::CurrentDirectory = $where
    # Cut short between the two: the service has its right already.
    $realClose = ${function:Close-One}
    function Close-One { throw "the power has gone" }
    Close-Settings
    Is "cut short: the service has its right" (Test-Mine "$own\config.toml") $true
    Is "cut short: it says so" ([IO.File]::ReadAllText($LogFile) -match "could not be closed.*the power has gone") $true
    ${function:Close-One} = $realClose
    foreach ($time in "first", "second") {
        Close-Settings
        Is "$time time, open" (Get-Open $own) "a.log a.mxf"
        Is "$time time, the names" (Test-Open $own) $true
        Is "$time time, the service" ((Test-Mine "$own\config.toml") -and (Test-Mine "$own\media_assets.db") -and (Test-Mine "$own\logs\a.log")) $true
        $now = (Get-Rights $own).GetSecurityDescriptorSddlForm("Access")
        if ($time -eq "second") { Is "nothing new the second time" $now $first }
        $first = $now
    }
    Is "people still put films there" ([bool]((Get-Rights "$own\films").GetAccessRules($true, $true, $Sid) | Where-Object { $_.IdentityReference.Value -eq "S-1-5-32-545" -and ($_.FileSystemRights -band 2) })) $true
    Is "and not settings" ([bool]((Get-Rights $own).GetAccessRules($true, $true, $Sid) | Where-Object { $_.IdentityReference.Value -eq "S-1-5-32-545" -and ($_.FileSystemRights -band 6) })) $false
    [IO.File]::WriteAllText("$own\config.toml.new", "x"); Remove-Item "$own\config.toml"; Move-Item "$own\config.toml.new" "$own\config.toml"
    New-Item -ItemType Directory "$own\previews" | Out-Null; [IO.File]::WriteAllText("$own\previews\a.webp", "x")
    Is "what is made later" (Get-Open $own) "a.log a.mxf"
    # One that was moved there keeps the rights that it had. So does one that a run which was cut short has not reached.
    $there = Join-Path $env:ProgramData "of before.toml"; [IO.File]::WriteAllText($there, "x"); Move-Item $there $own
    Is "moved there" (Test-Open "$own\of before.toml") $true
    Close-Settings
    Is "moved there, after the next run" (Get-Open $own) "a.log a.mxf"
    & icacls.exe "$own\media_assets.db" /grant "*S-1-5-32-546:R" | Out-Null
    & icacls.exe "$own\config.toml" /grant "*S-1-5-32-545:R" | Out-Null
    Close-Settings
    Is "what somebody has given stays" (Get-Open $own) "a.log a.mxf config.toml media_assets.db"
    Is "and the log says so" ([IO.File]::ReadAllText($LogFile) -match "can still read .*config\.toml") $true
    & icacls.exe "$own\config.toml" /remove:g "*S-1-5-32-545" | Out-Null
    # A clip that is still there from the time when the media were.
    function Reset-Own([string]$settings) {
        Remove-Item -LiteralPath $own -Recurse -Force; New-Settings $own
        [IO.File]::WriteAllText("$own\clip.mxf", "x"); [IO.File]::WriteAllText("$own\clip.mxf.json", "x"); [IO.File]::WriteAllText("$own\Reconfig media_assets.mxf", "x"); [IO.File]::WriteAllText("$own\config.toml", $settings)
    }
    $shut = "a.log a.mxf clip.mxf clip.mxf.json Reconfig media_assets.mxf"; $wide = "a.log a.mxf clip.mxf clip.mxf.json media_assets.db Reconfig media_assets.mxf"
    Reset-Own "[paths]`nwatch_folder = `"$($root.Replace('\', '/'))/watch`"`ntarget_folder = '$root\not\there\yet'"; Close-Settings
    Is "clips beside the settings" (Get-Open $own) $shut
    # A folder that lets nobody see or change its rights does not keep the rest open.
    Reset-Own ""; New-Item -ItemType Directory "$own\strange" | Out-Null
    & icacls.exe "$own\strange" /inheritance:r /grant:r "*S-1-5-19:(OI)(CI)F" | Out-Null
    $realGet = ${function:Get-Rights}
    function Get-Rights($path) { if ($path -like "*\strange") { throw [UnauthorizedAccessException] "not allowed" } else { & $realGet $path } }
    Close-Settings
    ${function:Get-Rights} = $realGet
    & icacls.exe "$own\strange" /reset | Out-Null
    Is "with a strange folder" (Get-Open $own) $shut
    Is "the log names it" ([IO.File]::ReadAllText($LogFile) -match "strange were left alone") $true
    # Media in the data folder, written by hand, under every name that it can have.
    $short = (New-Object -ComObject Scripting.FileSystemObject).GetFolder($own).ShortPath
    & cmd.exe /c mklink /J "$root\link" "$own\films" | Out-Null
    & cmd.exe /c mklink /J "$root\link of all" $own | Out-Null
    $names = [ordered]@{
        "a folder in it" = "target_folder = '$own\films'"; "itself" = "target_folder = '$own'"; "around it" = "target_folder = '$env:ProgramData'"
        "with /" = "target_folder = `"$($own.Replace('\', '/'))/films`""; "with \\" = "target_folder = `"$($own.Replace('\', '\\'))\\films`""
        "in capitals" = "watch_folder = '$($own.ToUpper())\FILMS'"; "with \\?\" = "watch_folder = '\\?\$own\films'"; "a short name" = "watch_folder = '$short\films'"
        "a link" = "target_folder = '$root\link'"; "a link of all" = "target_folder = '$root\link of all\new\one'"; "one more folder" = "target_folder = '$root\x'`n[[input_folders]]`npath = '$own\films' # x"
        "all in one line" = "input_folders = [ { path = '$root\a' }, { `"path`" = '$own\films' } ]"
    }
    foreach ($how in $names.Keys) {
        Reset-Own "[paths]`n# target_folder = 'Q:\of an example'`n$($names[$how])"; Close-Settings
        Is "media there, $how" (Get-Open $own) $wide
        Is "the log says why, $how" ([IO.File]::ReadAllText($LogFile) -match "is a folder of the media") $true
    }
    foreach ($odd in "target_folder = 'Q:\not here'", "target_folder = 'media'", "target_folder = '''$own\films'''", "target_folder = `"\q`"", "target_folder = '\\localhost\C$'", "`"target\u005ffolder`" = '$own\films'") {
        Reset-Own "[paths]`n$odd"; Close-Settings
        Is "not known: $odd" (Get-Open $own) $wide
    }
    # Closed by one upgrade, and then somebody puts the media there.
    Reset-Own ""; Close-Settings
    Is "closed" (Get-Open $own) $shut
    [IO.File]::WriteAllText("$own\config.toml", "[paths]`ntarget_folder = '$own\new'"); New-Item -ItemType Directory "$own\new" | Out-Null; [IO.File]::WriteAllText("$own\new\b.mxf", "x")
    Is "a clip of after that" (Test-Open "$own\new\b.mxf") $false
    $sure = [IO.File]::ReadAllText("$own\config.toml"); [IO.File]::WriteAllText("$own\config.toml", "$sure`n[[input_folders]]`npath = 'Q:\away'".Replace("$own\new", "Q:\new")); Close-Settings
    Is "not known, and closed before" ([IO.File]::ReadAllText($LogFile) -match "stays closed.*move them out") $true
    Is "and the settings are closed" (Test-Open "$own\config.toml") $false
    [IO.File]::WriteAllText("$own\config.toml", $sure)
    Close-Settings
    Is "opened again" (Get-Open $own) "a.log a.mxf b.mxf clip.mxf clip.mxf.json media_assets.db Reconfig media_assets.mxf"
    [IO.File]::WriteAllText("$own\config.toml", "[paths]`ntarget_folder = '$root\x'"); Close-Settings
    Is "and closed again, with the clips open" (Get-Open $own) "a.log a.mxf b.mxf clip.mxf clip.mxf.json Reconfig media_assets.mxf"
    foreach ($l in "$root\link", "$root\link of all") { [IO.Directory]::Delete($l) }
    # With an answer from before: somebody has the settings open now, or they are gone.
    Reset-Own ""; $early = Get-MediaAnswer
    $held = [IO.File]::Open("$own\config.toml", "Open", "Read", "None"); Close-Settings $early; $held.Dispose()
    Is "held open: the settings" (Test-Open "$own\config.toml") $false
    Is "held open: the database" (Test-Open "$own\media_assets.db") $true
    Reset-Own ""; $early = Get-MediaAnswer; Remove-Item -LiteralPath "$own\config.toml"; Close-Settings $early
    Is "gone: the rest" (Get-Open $own) $shut
    # The settings somewhere else than the data.
    $else = Join-Path $root "ρυθμίσεις [1]"; New-Item -ItemType Directory $else | Out-Null
    & icacls.exe $else /grant "*S-1-5-11:(OI)(CI)M" | Out-Null
    $rights = (Get-Rights $else).GetSecurityDescriptorSddlForm("Access")
    New-Settings $else
    Close-Settings
    Is "of another folder only the settings" (Get-Open $else) "a.log a.mxf media_assets.db"
    Is "the folder itself" (Get-Rights $else).GetSecurityDescriptorSddlForm("Access") $rights
    Is "the service there" (Test-Mine "$else\config.toml") $true
    Is "the log warns" ([IO.File]::ReadAllText($LogFile) -match "is open again") $true
    # The key of the encrypted port, as the account that the service had before has closed it.
    function Set-Key($dir) {
        New-Item -ItemType Directory $dir -Force | Out-Null; [IO.File]::WriteAllText("$dir\identity.pem", "x")
        & icacls.exe "$dir\identity.pem" /inheritance:r /grant:r "*S-1-5-18:F" "*S-1-5-32-544:F" "*S-1-5-19:F" | Out-Null
    }
    foreach ($dir in $own, $else) {
        New-Settings $dir; Set-Key "$dir\tls"
        Is "the key is closed to the account of now" (Test-Mine "$dir\tls\identity.pem") $false
        Close-Settings
        Is "the service has its key, in $(Split-Path $dir -Leaf)" "$(Test-Mine "$dir\tls\identity.pem") $(Test-Open "$dir\tls\identity.pem")" "True False"
        $first = (Get-Rights "$dir\tls\identity.pem").GetSecurityDescriptorSddlForm("Access")
        Close-Settings
        Is "nothing new for it the second time" (Get-Rights "$dir\tls\identity.pem").GetSecurityDescriptorSddlForm("Access") $first
        Remove-Item -LiteralPath "$dir\tls" -Recurse
    }
    Set-Key "$root\of somebody"; & cmd.exe /c mklink /J "$own\tls" "$root\of somebody" | Out-Null
    function Get-Far { "$((Get-Item -LiteralPath "$own\tls" -Force).Attributes) $((Get-Rights "$root\of somebody\identity.pem").GetSecurityDescriptorSddlForm("Access"))" }
    New-Settings $own; $first = Get-Far; Close-Settings
    Is "nothing changes through a link" (Get-Far) $first
    [IO.Directory]::Delete("$own\tls")
    & icacls.exe "$root\of somebody\identity.pem" /reset | Out-Null      # or it cannot be deleted
    # An account that Windows does not know, and no folder at all.
    $keepMe = $me; $me = "nobody-of-this-pc\at all"
    New-Settings (Join-Path $env:ProgramData "PlayoutTranscode"); Close-Settings
    Is "an unknown account" ([IO.File]::ReadAllText($LogFile) -match "could not be closed") $true
    $me = $keepMe
    $script:DataDir = "$root\not there"; Close-Settings
    Is "no folder" ([regex]::Matches([IO.File]::ReadAllText($LogFile), "could not be closed").Count) 2
    Is "accounts" ("LocalSystem", "", "NT AUTHORITY\LocalService", "NT AUTHORITY\NetworkService", ".\$env:USERNAME" | ForEach-Object { try { "$(Get-Sid $_)" } catch { "?" } } | Select-Object -First 4) "S-1-5-18 S-1-5-18 S-1-5-19 S-1-5-20"
    Remove-Item -LiteralPath $own, $else -Recurse -Force
    $script:DataDir = $keepData; $script:ConfigPath = $keepConfig; $script:LogFile = Join-Path $data "logs\installer.log"

    Case "where the media are is asked while the service still runs, and once"
    $line = $fake.Path
    Send-SvcStop
    Copy-Item -LiteralPath $data $own -Recurse
    $fake.Path = "`"$app\PlayoutTranscode.exe`" service-run --data-dir `"$own`" --config `"$own\config.toml`""
    Is "it starts there" (Start-AndWait) ""
    $realFind = ${function:Find-MediaInside}; $now = Get-Parts $app
    foreach ($how in "nothing", "away", "changed", "broken", "it starts meanwhile") {
        & icacls.exe $own /reset | Out-Null
        $script:states = @(); $script:how = $how      # not $asked: that is a parameter of install.ps1
        if ($how -eq "it starts meanwhile") { Send-SvcStop }
        function Find-MediaInside($data) {
            $script:states += (Get-Svc).State
            if ($how -eq "it starts meanwhile") { [void](Start-AndWait) }
            if ($how -eq "away") { @{ Why = "it cannot be seen where the NAS is" } }
            if ($how -eq "broken") { throw "odd" }
            if ($how -eq "changed") { [IO.File]::AppendAllText("$own\config.toml", "# saved meanwhile`r`n") }
        }
        Is "$how, exit code" (Run "Install" (New-Version $now)) 0
        Is "$how, asked" "$states" $(if ($how -eq "it starts meanwhile") { "Stopped" } else { "Running" })
        Is "$how, the service" (Get-Svc).State "Running"
        Is "$how, the settings are open" (Test-Open "$own\config.toml") $false
        Is "$how, the database is open" (Test-Open "$own\media_assets.db") ($how -in "away", "changed", "broken")
    }
    ${function:Find-MediaInside} = $realFind
    Is "the log says that they were changed" ([IO.File]::ReadAllText("$own\logs\installer.log") -match "were changed during the upgrade") $true
    Send-SvcStop; Remove-Tree $own; $fake.Path = $line; Read-Places
    Is "and back to its data" (Start-AndWait) ""
    Assert-Up $now
    Send-SvcStop      # as it was before this

    Case "secrets in the copy of the settings"
    $many = @('[server]', 'web_port = 4353', 'api_token = "S1"', '# api_token = "S2"', 'x = { a = 1, api_token = "S3" }', 'secret = """', 'S4', '"""', '"my-password" = "S5"', 'last = 1')
    $safe = @(Hide-Secrets $many)
    Is "a secret" ($safe -match "S\d") ""
    Is "the rest" (($safe -match '^(\[server\]|web_port = 4353|last = 1)$') -join ",") "[server],web_port = 4353,last = 1"
    Is "what is not of the installer" ((Test-Path -LiteralPath "$data\backups\of a person") -and (Test-Path -LiteralPath "$data\backups\media_assets-2020-01-01.db")) $true
    Is "the version on disk" (Get-Parts $app) "f"

    Case "a service that was made in another way"
    $fake.Path = "$app\PlayoutTranscode.exe run --data-dir `"$data`" --config `"$data\config.toml`""
    $fake.Process = Start-Process -FilePath "$app\PlayoutTranscode.exe" -ArgumentList "--data-dir `"$data`" run" -WindowStyle Hidden -PassThru
    Is "exit code" (Run "Install" (New-Version "g")) 0
    Assert-Up "g"
    Is "settings and database" (Get-Data) $was

    Case "removed"
    Set-Content -LiteralPath "$app\web-ui\notes.txt" "x"
    $held = [IO.File]::Open("$app\previous\LICENSE", "Open", "Read", "None")
    $MoveTries = 4
    Is "with a file held open, exit code" (Run "Uninstall") 22
    $MoveTries = 30
    # Let go while it waits, as a scanner of viruses does.
    function Start-Sleep { $held.Dispose() }
    Is "exit code" (Run "Uninstall") 0
    Remove-Item function:Start-Sleep
    Is "the service" ($null -eq $fake) $true
    Is "source in the Event Log" $source $false
    Is "what is left of the program" ((Get-ChildItem -LiteralPath $app -Recurse -File | ForEach-Object { $_.Name } | Sort-Object) -join " ") "notes of a person.txt notes.txt"
    Is "settings and database" (Get-Data) $was
    Is "shortcuts" @(Get-ChildItem -LiteralPath "$root\desktop", "$root\menu").Count 0

    Case "the secrets of the notifications go with -Purge, and only then"
    $keep = $app; $latin = [Text.Encoding]::GetEncoding(28591); $new = New-Version "s"
    foreach ($how in "done", "failed", "silent", "disabled", "died", "an old version", "not the entry of a service", "no program", "kept", "of another folder") {
        $app = Join-Path $root "with secrets"; $own = Join-Path $root "data with secrets"
        Remove-Tree $app; Remove-Tree $own
        Copy-Item -LiteralPath $new $app -Recurse; New-Item -ItemType Directory $own | Out-Null; Set-Content -LiteralPath "$own\config.toml" "x"
        $exe = "$app\PlayoutTranscode.exe"
        # The payload can be of before this or after it.
        $bytes = $latin.GetString([IO.File]::ReadAllBytes($exe)).Replace("forget-secrets: done", "forget-secrets: gone")
        [IO.File]::WriteAllBytes($exe, $latin.GetBytes($bytes + $(if ($how -ne "an old version") { "forget-secrets: done" })))
        $entry = if ($how -eq "not the entry of a service") { "run" } else { "service-run" }
        $words = 0; $fake = @{ Path = "`"$exe`" $entry --data-dir `"$own`" --config `"$own\config.toml`""; Forget = $how }
        if ($how -eq "no program") { Remove-Item -LiteralPath $exe }
        if ($how -eq "of another folder") { $fake.Path = $fake.Path.Replace($app, "$root\elsewhere") }
        $Language = if ($how -eq "failed") { "el" } else { "en" }
        $ForgetLimit = if ($how -eq "died") { 30 } else { 3 }      # that one must not wait for it
        $wipe = $how -ne "kept"; $began = Get-Date
        Is "$how, exit code" (Run "Uninstall" -Purge:$wipe) 0
        Is "$how, in time" (((Get-Date) - $began).TotalSeconds -lt 15) $true
        Is "$how, asked" $words $(if ($how -in "done", "failed", "silent", "disabled", "died") { 1 } else { 0 })
        Is "$how, it says that they may be there" ($Text -match $(if ($how -eq "failed") { "ο κωδικός του email .* μπορεί να έμειναν στο Credential Manager" } else { "may still be in the Windows Credential Manager" })) ($how -notin "done", "kept", "of another folder")
        Is "$how, the service" ($null -eq $fake) ($how -ne "of another folder")
        Is "$how, the program" (Test-Path -LiteralPath $exe) $false
        Is "$how, the settings" (Test-Path -LiteralPath "$own\config.toml") ($how -in "kept", "of another folder")
        if ($how -eq "silent") { Is "$how, its process" @(Get-Process ping -ErrorAction SilentlyContinue | Where-Object { $_.StartTime -ge $began }).Count 0 }
    }
    $Language = "en"; $ForgetLimit = 3; $fake = $null; $app = $keep

    Case "again over the same data, and removed with it"
    $films = "$data\media"; New-Item -ItemType Directory -Force $films, "$films\sidecars", "$data\previews", "$data\tls" | Out-Null
    foreach ($f in "$films\film.mp4", "$films\sidecars\film.uuid.json", "$data\bin.txt", "$data\logs\notes.txt", "$data\film.mp4", "$data\previews\1.thumb.jpg", "$data\hardware-test.json", "$data\tls\identity.pem", "$data\tls\identity.tmp") { Set-Content -LiteralPath $f "x" }
    $log = [IO.File]::ReadAllText("$data\logs\installer.log")
    function Read-Places { & $realPlaces; if (-not $script:Svc) { $script:DataDir = $data; $script:ConfigPath = "$data\config.toml" } }
    Is "exit code" (Run "Install" (New-Version "h")) 0
    ${function:Read-Places} = $realPlaces
    Is "settings and database" (Get-Data) $was
    # Names that the service gives, and one of a person that is almost the same.
    foreach ($f in "config.20261225-201500.bak.toml", "config.mine.bak.toml", "hardware-test.tmp", "media_assets.db-journal", "backups\.media_assets-2026-12-25.db.1.tmp", "backups\.media_assets-2026-12-25.db.1.tmp-journal", "backups\.pre-migration-1.tmp-journal") { Set-Content -LiteralPath "$data\$f" "x" }

    # An older folder of the program, whose uninstaller is still there.
    $keep = $app; $id = $fake.Process.Id; $all = @(Get-ChildItem -LiteralPath $data -Recurse -File).Count
    $app = Join-Path $root "older"; Copy-Item -LiteralPath (New-Version "o") $app -Recurse
    Is "of an older folder, exit code" (Run "Uninstall" -Purge) 0
    Is "said" ($Text -match "another folder") $true
    Is "what is left of it" (Test-Path -LiteralPath "$app\PlayoutTranscode.exe") $false
    # Its list of files was cut short, or is full of zeros, and somebody keeps a film in there.
    foreach ($damage in "$("0" * 64)  LICENSE`r`n0123", "`0`0`0`0`0`0`0`0", "$("0" * 64)  `r`n$("0" * 64)  .`r`n$("0" * 64)  ..\film.mp4`r`n$("0" * 64)  web-ui") {
        $app = Join-Path $root "older"; Remove-Item -LiteralPath $app -Recurse -Force -ErrorAction SilentlyContinue; Copy-Item -LiteralPath "$root\new o" $app -Recurse
        foreach ($f in "$app\film.mp4", "$root\film.mp4", "$app\web-ui\film.mp4") { Set-Content -LiteralPath $f "x" }
        [IO.File]::WriteAllText("$app\SHA256SUMS.txt", $damage)
        Is "with a damaged list, exit code" (Run "Uninstall") 0
        Is "the program is gone" (Test-Path -LiteralPath "$app\PlayoutTranscode.exe") $false
        Is "the films" @("$app\film.mp4", "$root\film.mp4", "$app\web-ui\film.mp4" | Where-Object { Test-Path -LiteralPath $_ }).Count 3
    }
    $app = $keep
    Is "the same program still runs" $fake.Process.Id $id
    Is "the files of the data" @(Get-ChildItem -LiteralPath $data -Recurse -File).Count $all

    # A disk that is not there: if this were not refused, nothing could be lost.
    $free = 68..90 | ForEach-Object { [string][char]$_ } | Where-Object { -not (Test-Path "$_`:\") } | Select-Object -Last 1
    $path = $fake.Path; $fake.Path = "`"$app\PlayoutTranscode.exe`" service-run --data-dir `"$free`:\.`""
    Is "data in the root of a disk, exit code" (Run "Uninstall" -Purge) 20
    Is "the same program still runs" $fake.Process.Id $id
    $fake.Path = $path

    $realRemove = ${function:Remove-Svc}
    function Remove-Svc { & $realRemove; $script:held = [IO.File]::Open("$data\media_assets.db", "Open", "Read", "ReadWrite") }
    $MoveTries = 4; $fake.Forget = "failed"
    Is "with the database open, exit code" (Run "Uninstall" -Purge) 22
    $MoveTries = 30
    ${function:Remove-Svc} = $realRemove
    Is "said where" $Text.Contains($data) $true
    Is "said of the secrets" ($Text -match "may still be in the Windows Credential Manager") $true
    Is "settings and database" (Get-Data) $was
    $held.Dispose()
    function Read-Places { & $realPlaces; if (-not $script:Svc) { $script:DataDir = $data; $script:ConfigPath = "$data\config.toml" } }
    Is "exit code" (Run "Uninstall" -Purge) 0
    Is "said of the secrets, with no service to ask" ($Text -match "may still be in the Windows Credential Manager") $true
    ${function:Read-Places} = $realPlaces
    Is "what is left" ((Get-ChildItem -LiteralPath $data -Recurse -File | ForEach-Object { $_.FullName.Substring($data.Length + 1) } | Sort-Object) -join " ") "bin.txt config.mine.bak.toml film.mp4 logs\notes.txt media\film.mp4 media\sidecars\film.uuid.json"
    New-Item -ItemType Directory "$root\elsewhere" | Out-Null
    foreach ($f in "station.toml", "station.toml.tmp", "of a person.toml.tmp") { Set-Content -LiteralPath "$root\elsewhere\$f" "x" }
    $script:DataDir = $data; $script:ConfigPath = "$root\elsewhere\station.toml"; Remove-Data
    Is "what is left of settings in another folder" ((Get-ChildItem -LiteralPath "$root\elsewhere").Name -join " ") "of a person.toml.tmp"
    New-Item -ItemType Directory -Force "$data\logs" | Out-Null
    [IO.File]::WriteAllText("$data\logs\installer.log", $log)

    } elseif ($Part -eq 2) {
    Is "exit code" (Run "Install" (New-Version "b")) 0
    Is "exit code" (Run "Install" (New-Version "c")) 0
    Assert-Up "c"

    Case "a file is locked"
    $d = New-Version "d"; $MoveTries = 4
    foreach ($locked in "web-ui\dist\index.html", "PlayoutTranscode.exe", "Requirements\ffmpeg\bin\ffmpeg.txt") {
        if ($locked -eq "PlayoutTranscode.exe") {
            # The program itself cannot be held while it runs, so from the moment that it has stopped.
            $realSwitch = ${function:Switch-Files}
            function Switch-Files($from) { $script:held = [IO.File]::Open("$app\$locked", "Open", "Read", "None"); & $realSwitch $from }
            $realUndo = ${function:Undo-Switch}
            function Undo-Switch { $held.Dispose(); & $realUndo }
        } else { $held = [IO.File]::Open("$app\$locked", "Open", "Read", "Read") }
        Is "$locked, exit code" (Run "Install" $d) 21
        $held.Dispose()
        if ($locked -eq "PlayoutTranscode.exe") { ${function:Switch-Files} = $realSwitch; ${function:Undo-Switch} = $realUndo }
        Assert-Up "c"
        $d = New-Version "d"
    }
    Is "the version before is still kept" (Get-Parts "$app\previous") "b"
    $MoveTries = 30

    Case "the new files are not whole, as with a full disk"
    [IO.File]::WriteAllText("$d\web-ui\dist\index.html", ""); $id = $fake.Process.Id
    Is "exit code" (Run "Install" $d) 20
    Is "the same program still runs" $fake.Process.Id $id
    Assert-Up "c"

    Case "no room for the copy of the data"
    $realCopy = ${function:Copy-Any}
    function Copy-Any($from, $to) { [IO.File]::WriteAllText($to, "half"); throw "There is not enough space on the disk." }
    Is "exit code" (Run "Install" (New-Version "d")) 21
    ${function:Copy-Any} = $realCopy
    $realFree = ${function:Get-FreeMB}; $id = $fake.Process.Id
    function Get-FreeMB { 15 }
    Is "no room for the copy, exit code" (Run "Install" (New-Version "z")) 20
    ${function:Get-FreeMB} = $realFree
    Is "the same program still runs" $fake.Process.Id $id
    Assert-Up "c"
    Is "half copies" @(Get-ChildItem -LiteralPath "$data\backups" -Filter "*.part").Count 0

    Case "the new version does not start"
    $reason = "Refusing to start: this and that"
    Is "ends at once, exit code" (Run "Install" (New-Version "e" "$env:WINDIR\System32\where.exe")) 21
    Is "it says why" ($Text -match "this and that") $true
    $reason = ""
    Assert-Up "c"
    Is "settings and database" (Get-Data) $was
    $realStart = ${function:Send-SvcStart}; $StartLimit = 4
    function Send-SvcStart { if ((Get-Parts $app) -eq "d") { $fake.Silent = $true } else { & $realStart } }
    function Send-SvcStop { $fake.Silent = $false; if ($fake.Process -and -not $fake.Process.HasExited) { $fake.Process.Kill(); $fake.Process.WaitForExit() } }
    $d = New-Version "d"
    $realUndo = ${function:Undo-Switch}
    function Undo-Switch { & $realUndo; $script:StartLimit = 60 }
    Is "never answers, exit code" (Run "Install" $d) 21
    ${function:Undo-Switch} = $realUndo; ${function:Send-SvcStart} = $realStart; $StartLimit = 60
    Assert-Up "c"

    Case "a copy from another folder has the port"
    $foreign = "$root\foreign"; New-Item -ItemType Directory "$foreign\data" | Out-Null
    Copy-Item -Path "$(New-Version "x")\*" $foreign -Recurse
    [IO.File]::WriteAllText("$foreign\data\config.toml", [IO.File]::ReadAllText("$data\config.toml").Replace($root, "$foreign\data"))
    $realSwitch = ${function:Switch-Files}; $StartLimit = 8
    # The service is said to run, and does not listen.
    function Send-SvcStart { $fake.Silent = $true }
    function Switch-Files($from) {
        & $realSwitch $from
        $script:stranger = Start-Process -FilePath "$foreign\PlayoutTranscode.exe" -ArgumentList "--data-dir `"$foreign\data`" run" -WindowStyle Hidden -PassThru
        for ($i = 0; $i -lt 60 -and $stranger.Id -notin @(Get-PortOwners); $i++) { Start-Sleep -Milliseconds 250 }
        Is "it listens" ($stranger.Id -in @(Get-PortOwners)) $true
    }
    function Undo-Switch { $stranger.Kill(); $stranger.WaitForExit(); ${function:script:Send-SvcStart} = $realStart; $script:StartLimit = 60; & $realUndo }
    Is "exit code" (Run "Install" (New-Version "d")) 21
    Is "said who has it" ($Text -match "Port $Port is taken by PlayoutTranscode \(process $($stranger.Id)\)") $true
    ${function:Undo-Switch} = $realUndo; ${function:Switch-Files} = $realSwitch; ${function:Send-SvcStart} = $realStart; $StartLimit = 60
    Assert-Up "c"

    Case "the service does not stop"
    $fake.Stuck = $true; $StopLimit = 2; $id = $fake.Process.Id
    function Send-SvcStop { if (-not $fake.Stuck -and $fake.Process -and -not $fake.Process.HasExited) { $fake.Process.Kill(); $fake.Process.WaitForExit() } }
    Is "install, exit code" (Run "Install" (New-Version "d")) 20
    Is "uninstall, exit code" (Run "Uninstall") 20
    Is "the same program still runs" $fake.Process.Id $id
    $fake.Stuck = $false; Assert-Up "c"
    # It takes the request, and is done with it a while after the installer has given up.
    function Send-SvcStop { if ($fake.StopAt -or -not $fake.Process -or $fake.Process.HasExited) { return }; $fake.StopAt = (Get-Date).AddSeconds($fake.Slow) }
    $fake.Slow = 6
    Is "stops too late, exit code" (Run "Install" (New-Version "d")) 20
    Is "it was started again" ($fake.Process.Id -ne $id) $true
    Assert-Up "c"
    $fake.Slow = 0; $StopLimit = 20

    Case "something in the version before is held open"
    $MoveTries = 4
    $held = [IO.File]::Open("$app\previous\LICENSE", "Open", "Read", "None")
    Is "the first upgrade, exit code" (Run "Install" (New-Version "d")) 0
    Is "the version on disk" (Get-Parts $app) "d"
    $id = $fake.Process.Id
    Is "the second, exit code" (Run "Install" (New-Version "f")) 20
    Is "the same program still runs" $fake.Process.Id $id
    Is "the version on disk" (Get-Parts $app) "d"
    $held.Dispose()
    $MoveTries = 30
    Is "when it is let go, exit code" (Run "Install" (New-Version "f")) 0
    Assert-Up "f"
    Is "the version before" (Get-Parts "$app\previous") "d"

    Case "the old files cannot go back"
    $realUndo = ${function:Undo-Switch}
    function Undo-Switch { throw ("something else is wrong " + "x" * 900) }
    $starts = 0; function Send-SvcStart { $script:starts++; & $realStart }
    Is "exit code" (Run "Install" (New-Version "g" "$env:WINDIR\System32\where.exe")) 22
    Is "a start all the same" $starts 2
    Is "short enough for the window" ($Text.Length -lt 1000) $true
    ${function:Undo-Switch} = $realUndo; ${function:Send-SvcStart} = $realStart
    Is "the next time, exit code" (Run "Install" (New-Version "h")) 0
    Assert-Up "h"
    Is "the version before" (Get-Parts "$app\previous") "f"

    } else {
    Is "exit code" (Run "Install" (New-Version "c")) 0
    Case "the PC goes down half way"
    $steps = 0
    for ($cut = 1; $cut -le 40; $cut++) {
        $d = New-Version "d"
        Send-SvcStop
        $script:left = $cut
        function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
        $whole = try { Switch-Files $d; $true } catch { $false }
        ${function:Move-Any} = $realMove
        Is "after $cut moves there is a program" (Test-Path -LiteralPath "$app\PlayoutTranscode.exe") $true
        # Also down in the middle of putting it right.
        if ($cut % 2) {
            $script:left = [int]($cut / 2)
            function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
            try { Undo-Switch } catch { }
            ${function:Move-Any} = $realMove
        }
        $script:gone = 0
        function Move-Any($from, $to, $aside) { & $realMove $from $to $aside; if (-not (Test-Path -LiteralPath "$app\PlayoutTranscode.exe")) { $script:gone++ } }
        Undo-Switch
        ${function:Move-Any} = $realMove
        Is "moments without a program on the way back" $gone 0
        Is "after $cut moves, put right" (Get-Parts $app) "c"
        $steps++
        if ($whole) { break }
    }
    Is "places where it was cut" ($steps -gt 8) $true
    $d = New-Version "d"; $script:left = 5
    function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
    try { Switch-Files $d } catch { }
    ${function:Move-Any} = $realMove
    Send-SvcStart
    Is "the next installation, exit code" (Run "Install" (New-Version "d")) 0
    Assert-Up "d"
    Is "the version before is the whole old one" (Get-Parts "$app\previous") "c"


    Case "the note of an upgrade that was cut short is damaged"
    foreach ($damage in "", "`0`0`0`0", "C:\somewhere`n1|LICENSE") {
        $before = Get-Parts $app
        Send-SvcStop
        $script:left = 5
        function Move-Any($from, $to, $aside) { if (--$script:left -lt 0) { throw "cut" }; & $realMove $from $to $aside }
        try { Switch-Files (New-Version "i") } catch { }
        ${function:Move-Any} = $realMove
        Is "it was cut in the middle" ((Get-Parts $app) -ne $before) $true
        [IO.File]::WriteAllText("$app\.old\.moving", $damage)
        Undo-Switch
        Is "put right" ((Get-Parts $app) -replace "i$") $before
        Is "leftovers" (Test-Path -LiteralPath "$app\.old") $false
        Is "the version before" (Get-Parts "$app\previous") "c"
    }
    # Cut after the note was deleted, with what an undo had left still there.
    New-Item -ItemType Directory "$app\.old\.undone" | Out-Null
    Send-SvcStart
    Is "back, exit code" (Run "Previous") 0
    Assert-Up "c"
    Remove-Item -LiteralPath "$app\previous" -Recurse
    Is "back without a version before, exit code" (Run "Previous") 20
    Assert-Up "c"

    Case "where the data is, when the service line does not say"
    $keep = $fake; $here = $app
    foreach ($line in @('"D:\Program Files\X\PlayoutTranscode.exe" service-run', "$env:ProgramData\PlayoutTranscode"), @('D:\Program Files (x86)\X\PlayoutTranscode.exe run', "$env:ProgramData\PlayoutTranscode"),
        @('"D:\Play out\PlayoutTranscode.exe" service-run', "D:\Play out"), @('"D:\X\PlayoutTranscode.exe" service-run --data-dir D:\Data\', "D:\Data"), @('"D:\X\PlayoutTranscode.exe" service-run --data-dir "D:\My data\"', "D:\My data"), @('"D:\X\PlayoutTranscode.exe" service-run --data-dir=E:\', "E:\.")) {
        $fake = @{ Path = $line[0] }
        Read-Places
        Is $line[0] $DataDir $line[1]
        Is "its settings" $ConfigPath "$($line[1])\config.toml"
    }
    $fake = $keep; Read-Places

    if ($Baseline) {
        Case "from 1.0.0, and back"
        Send-SvcStop
        $app = Join-Path $root "Program Files\1.0.0"
        New-Item -ItemType Directory $app | Out-Null
        Copy-Item -Path "$Baseline\*" $app -Recurse
        $fake.Path = "`"$app\PlayoutTranscode.exe`" service-run --data-dir `"$data`" --config `"$data\config.toml`""
        Is "starts" (Start-AndWait) ""
        Is "version" (Get-Health).version "1.0.0"
        $new = Join-Path $root "whole"
        Copy-Item -LiteralPath $Payload $new -Recurse
        # The lock of the data: 1.0.0 only writes its number there, the new one holds the file.
        function Get-Second($exe) {
            $p = Start-Process -FilePath $exe -ArgumentList "--data-dir `"$data`" run --config `"$data\config.toml`"" -NoNewWindow -PassThru -RedirectStandardError "$root\second.txt" -RedirectStandardOutput "$root\second.out"
            if (-not $p.WaitForExit(20000)) { $p.Kill(); $p.WaitForExit(); return "it runs" }
            if ([IO.File]::ReadAllText("$root\second.txt") -match "another PlayoutTranscode instance \(pid $($fake.Process.Id)\) is already using this data directory") { "refused" } else { [IO.File]::ReadAllText("$root\second.txt") }
        }
        Is "the new one beside a 1.0.0 that runs" (Get-Second "$new\PlayoutTranscode.exe") "refused"
        Is "exit code" (Run "Install" $new) 0
        Is "version" ((Get-Health).version -ne "1.0.0") $true
        Is "FFmpeg is found" (Get-Health).toolchain_ready $true
        & (Join-Path $PSScriptRoot "check-payload.ps1") $app
        Is "back, exit code" (Run "Previous") 0
        Is "version" (Get-Health).version "1.0.0"
        Is "the install.ps1 that is there" (Get-FileHash -LiteralPath "$app\install.ps1").Hash (Get-FileHash -LiteralPath "$repo\installer\install.ps1").Hash
        Is "the one of 1.0.0" (Get-FileHash -LiteralPath "$app\install.ps1.before").Hash (Get-FileHash -LiteralPath "$Baseline\install.ps1").Hash
        Is "forth, exit code" (Run "Previous") 0
        Is "version" ((Get-Health).version -ne "1.0.0") $true
        Is "1.0.0 beside the new one" (Get-Second "$Baseline\PlayoutTranscode.exe") "refused"
        Is "the new one beside the new one" (Get-Second "$app\PlayoutTranscode.exe") "refused"
        # The power goes, and Windows gives the number to something else: here to this PowerShell.
        foreach ($left in "$PID", "$PID`n") {
            $fake.Process.Kill(); $fake.Process.WaitForExit()
            [IO.File]::WriteAllText("$data\playout-transcode.lock", $left)
            Is "starts over the number of another program" (Start-AndWait) ""
        }
        $fake.Process.Kill()
        Is "starts at once after a kill" (Start-AndWait) ""
        Is "settings and database" (Get-Data) $was
    }
    }

    Case "secrets"
    $log = [IO.File]::ReadAllText("$data\logs\installer.log")
    Is "the token in the log" $log.Contains("not-to-be-seen") $false
    Is "the log says something" ($log.Length -gt 1000) $true
} finally {
    foreach ($p in $fake.Process, $stranger) { if ($p -and -not $p.HasExited) { $p.Kill(); $p.WaitForExit() } }
    for ($i = 0; $i -lt 10 -and (Test-Path -LiteralPath $root); $i++) { Start-Sleep -Milliseconds 300; Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue }
}
if (Test-Path -LiteralPath $root) { $failed += "left behind: $root" }
Out-Host -InputObject "$passed checks passed, $($failed.Count) failed"
$failed | ForEach-Object { Out-Host -InputObject "  $_" }
exit [int]($failed.Count -gt 0)
