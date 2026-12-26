<#
.SYNOPSIS
    Really install, upgrade and remove PlayoutTranscode, silently, on a PC that may be thrown away.

.DESCRIPTION
    For the Windows runner of the CI. It installs the service under its real name, so it refuses to
    run where one is already, or where there is data of one, and anywhere else than in the CI without
    -ThrowAwayPC. What can be tried without installing is in test-installer.ps1.

    The film that 1.0.0 has taken in keeps its uuid, trims and sub-clip through every upgrade.

.PARAMETER Setup
    The installer that build-installer.ps1 has made.

.PARAMETER Baseline
    A folder with 1.0.0: exe, install.ps1, web-ui.

.PARAMETER Ffmpeg
    The `bin` of an FFmpeg, to make the films with.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Setup, [Parameter(Mandatory)][string]$Baseline, [Parameter(Mandatory)][string]$Ffmpeg, [switch]$ThrowAwayPC)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$name = "PlayoutTranscode"; $data = "$env:ProgramData\$name"; $app = "$env:ProgramFiles\$name"; $api = "http://127.0.0.1:4353"
if (-not $env:GITHUB_ACTIONS -and -not $ThrowAwayPC) { throw "This installs a service for real. It is for the CI, or with -ThrowAwayPC for a PC that can be thrown away." }
if ((Get-Service $name -ErrorAction SilentlyContinue) -or (Test-Path -LiteralPath $data) -or (Test-Path -LiteralPath $app)) { throw "$name is installed here, or has data here. Not touching it." }
$Setup, $Baseline, $Ffmpeg = $Setup, $Baseline, $Ffmpeg | ForEach-Object { (Resolve-Path -LiteralPath $_).ProviderPath }

$failed = 0
function Is($what, $got, $want) {
    if ("$got" -ceq "$want") { Write-Host "    ok    $what" } else { $script:failed++; Write-Host "    FAIL  $what is '$got' and not '$want'" -ForegroundColor Red }
}
function Case($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Wait-For($what, [scriptblock]$is, $seconds = 90) {
    for ($end = (Get-Date).AddSeconds($seconds); (Get-Date) -lt $end; Start-Sleep -Milliseconds 300) { try { $r = & $is; if ($r) { return $r } } catch { } }
    throw "Waited $seconds s for $what"
}
function Install-Setup([string[]]$with) {
    $p = Start-Process -FilePath $Setup -ArgumentList (@("/S") + @($with | Where-Object { $_ })) -PassThru -Wait
    $p.ExitCode
}
# The uninstaller goes on in a copy of itself, and its own process ends at once.
function Remove-Setup($dir, [string[]]$with) {
    $p = Start-Process -FilePath "$dir\uninstall.exe" -ArgumentList (@("/S") + @($with | Where-Object { $_ }) + "_?=$dir") -PassThru -Wait
    $p.ExitCode
}
function Get-Svc { Get-CimInstance Win32_Service -Filter "Name='$name'" }
function Send-Json($method, $path, $body) { Invoke-RestMethod "$api$path" -Method $method -ContentType "application/json" -Body ($body | ConvertTo-Json) -UseBasicParsing }
function Get-Assets { $a = Invoke-RestMethod "$api/api/v2/assets" -UseBasicParsing; $a }
function Get-Kept { (Get-Assets | Where-Object { $_.display_name -in "film", "part of it" } | Sort-Object uuid | ForEach-Object { "$($_.uuid) $($_.parent_uuid) $($_.trim_in_ms) $($_.trim_out_ms) $($_.duration_ms) $($_.status) $($_.current_path)" }) -join "`n" }
function New-Film($called, $seconds, $size) {
    & "$Ffmpeg\ffmpeg.exe" -v error -y -f lavfi -i "testsrc2=s=${size}:r=25:d=$seconds" -f lavfi -i "sine=d=$seconds" -c:v libx264 -preset ultrafast -c:a aac "$media\$called.mp4"
    if ($LASTEXITCODE) { throw "ffmpeg failed" }
    Move-Item "$media\$called.mp4" "$media\watch\$called.mp4"
}
function Assert-New {
    $s = Get-Svc
    Is "service" "$($s.State) $($s.StartMode) $($s.StartName)" "Running Auto NT AUTHORITY\LocalService"
    Is "service line" $s.PathName "`"$app\$name.exe`" service-run --data-dir `"$data`" --config `"$data\config.toml`""
    Is "version" (Invoke-RestMethod "$api/api/health" -UseBasicParsing).version $version
    Is "the page" ((Invoke-WebRequest "$api/" -UseBasicParsing).Content -match "assets/index-") $true
    & "$PSScriptRoot\check-payload.ps1" $app
    Is "the films, their trims and sub-clips" (Get-Kept) $kept
    Is "config.toml" (Get-FileHash -LiteralPath "$data\config.toml").Hash $config
    $u = Get-ItemProperty "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$name"
    Is "in the list of programs" "$($u.DisplayVersion) $($u.InstallLocation)" "$version $app"
    Is "leftovers" (@(".new", ".old") | Where-Object { Test-Path -LiteralPath "$app\$_" }) ""
}
$version = [regex]::Match([IO.File]::ReadAllText("$PSScriptRoot\..\Cargo.toml"), '(?m)^version = "([^"]+)"').Groups[1].Value
$rules = @(Get-NetFirewallRule).Count
$media = "$env:SystemDrive\Media of the test"
$log = "$data\logs\installer.log"
try {
    Case "1.0.0, as it installs itself, with a film"
    New-Item -ItemType Directory "$media\watch", "$media\target", $app, $data | Out-Null
    & icacls.exe $media /grant "NT AUTHORITY\LocalService:(OI)(CI)M" /T /Q | Out-Null
    Copy-Item "$Baseline\*" $app -Recurse
    New-Item -ItemType Directory "$app\Requirements\ffmpeg\bin" -Force | Out-Null
    Copy-Item "$Ffmpeg\ff*.exe" "$app\Requirements\ffmpeg\bin"
    [IO.File]::WriteAllText("$data\config.toml", "initialized = true`r`n[server]`r`nweb_port = 4353`r`n[paths]`r`nwatch_folder = '$media\watch'`r`ntarget_folder = '$media\target'`r`n[ingestion]`r`nsettle_secs = 1`r`npoll_secs = 2`r`n")
    # In PowerShell 7: Windows PowerShell loses the quotes of its service line, and sc.exe refuses it (1639).
    & pwsh.exe -NoProfile -ExecutionPolicy Bypass -File "$app\install.ps1" | Out-Host
    [void](Wait-For "1.0.0" { (Invoke-RestMethod "$api/api/health" -UseBasicParsing).version -eq "1.0.0" })
    Is "its service line" (Get-Svc).PathName "`"$app\$name.exe`" service-run --data-dir `"$data`" --config `"$data\config.toml`""
    New-Film "film" 8 "640x360"
    $film = Wait-For "the film" { Get-Assets | Where-Object { $_.display_name -eq "film" -and $_.status -eq "ready" } } 180
    [void](Send-Json Put "/api/assets/$($film.uuid)/trim" @{ trim_in_ms = 1000; trim_out_ms = 5000 })
    [void](Send-Json Post "/api/assets/$($film.uuid)/subclip" @{ display_name = "part of it"; trim_in_ms = 2000; trim_out_ms = 3000 })
    $kept = Get-Kept; Write-Host $kept
    Is "assets" @($kept -split "`n").Count 2
    $config = (Get-FileHash -LiteralPath "$data\config.toml").Hash

    Case "upgrade from 1.0.0"
    Is "exit code" (Install-Setup) 0
    Assert-New
    $copy = @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*")
    Is "copies of the data" $copy.Count 1
    Is "what is in it" ((Get-ChildItem -LiteralPath $copy[0].FullName | ForEach-Object { $_.Name }) -join " ") "config.toml media_assets.db"

    Case "the database comes back from its copy"
    Stop-Service $name
    [void](Wait-For "the end of the process" { -not (Get-Process $name -ErrorAction SilentlyContinue) })
    Remove-Item "$data\media_assets.db*"
    Copy-Item "$($copy[0].FullName)\media_assets.db*" $data
    Start-Service $name
    [void](Wait-For "the service" { Invoke-RestMethod "$api/api/health" -UseBasicParsing })
    Is "the films, their trims and sub-clips" (Get-Kept) $kept

    Case "upgrade from one 4 to the next"
    $id = (Get-Svc).ProcessId
    Is "exit code" (Install-Setup) 0
    Is "started again" ((Get-Svc).ProcessId -ne $id) $true
    Assert-New

    Case "while an encode is running"
    New-Film "long" 120 "1920x1080"
    $encoding = { Get-CimInstance Win32_Process -Filter "Name='ffmpeg.exe' AND ParentProcessId=$((Get-Svc).ProcessId)" }
    [void](Wait-For "the encode" $encoding)
    $id = (Get-Svc).ProcessId
    Is "exit code" (Install-Setup) 10
    Is "the service was left alone" (Get-Svc).ProcessId $id
    Is "the encode was running all the time" ([bool](& $encoding)) $true
    Is "exit code with /YES" (Install-Setup "/YES") 0
    # The service of now has its own: it encodes again, and makes the previews after that.
    $left = { @(Get-CimInstance Win32_Process -Filter "Name='ffmpeg.exe'" | Where-Object { $_.ParentProcessId -ne (Get-Svc).ProcessId }).Count }
    Is "FFmpeg left from the version before" (& $left) 0
    Assert-New
    [void](Wait-For "the film that was interrupted" { Get-Assets | Where-Object { $_.display_name -eq "long" -and $_.status -eq "ready" } } 400)
    Is "FFmpeg left alone after the end" (& $left) 0

    Case "a file is held open"
    $held = [IO.File]::Open("$app\web-ui\dist\index.html", "Open", "Read", "Read")
    Is "exit code" (Install-Setup) 21
    $held.Dispose()
    Assert-New

    Case "no port opened, and nothing that starts it again after a clean stop"
    Is "rules of the firewall" @(Get-NetFirewallRule).Count $rules
    Is "failure flag" ((& sc.exe qfailureflag $name | Out-String) -match ":\s*TRUE") $false
    Is "listening only here" ((Get-NetTCPConnection -LocalPort 4353 -State Listen).LocalAddress | Select-Object -Unique) "127.0.0.1"

    Case "a start that is refused is in the Event Log, in words"
    Stop-Service $name
    $text = [IO.File]::ReadAllText("$data\config.toml")
    [IO.File]::WriteAllText("$data\config.toml", $text.Replace("[server]", "[server]`r`nbind_address = `"0.0.0.0`""))
    $since = Get-Date
    & sc.exe start $name | Out-Null
    $e = Wait-For "the entry" { Get-WinEvent -FilterHashtable @{ LogName = "Application"; ProviderName = $name; StartTime = $since.AddSeconds(-1) } | Select-Object -First 1 } 30
    Is "the text, with nothing around it" ($e.Message -match "^PlayoutTranscode stopped: .*Refusing to start") $true
    $quoted = powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ". '$PSScriptRoot\..\installer\install.ps1' -Action None; Get-Reason ([datetime]'$($since.AddSeconds(-1).ToString("s"))')"
    Is "the installer finds it too" ("$quoted" -match "Refusing to start") $true
    [IO.File]::WriteAllText("$data\config.toml", $text)
    [void](Wait-For "the end" { (Get-Svc).State -eq "Stopped" })
    Start-Service $name
    [void](Wait-For "the service" { Invoke-RestMethod "$api/api/health" -UseBasicParsing })
    Is "config.toml" (Get-FileHash -LiteralPath "$data\config.toml").Hash $config

    Case "removed"
    Is "exit code" (Remove-Setup $app) 0
    Is "service" ([bool](Get-Svc)) $false
    Is "source in the Event Log" (Test-Path "HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Application\$name") $false
    Is "what is left of the program" ((Get-ChildItem -LiteralPath $app -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object { $_.Name }) -join " ") "uninstall.exe"
    Is "in the list of programs" (Test-Path "HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$name") $false
    Is "shortcuts" (Test-Path "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\$name") $false
    Is "config.toml" (Get-FileHash -LiteralPath "$data\config.toml").Hash $config
    Is "database" (Test-Path -LiteralPath "$data\media_assets.db") $true
    Is "media" (Test-Path -LiteralPath $film.current_path) $true
    Remove-Item -LiteralPath $app -Recurse

    Case "again, in another folder with Greek and spaces: everything is found again"
    $app = "$env:SystemDrive\Εκπομπή με κενά\Μετατροπέας"
    Is "exit code" (Install-Setup "/D=$app") 0
    Assert-New
    Is "exit code" (Remove-Setup $app) 0

    Case "a disk that fills up"
    $vhd = "$env:TEMP\small.vhd"
    "create vdisk file=`"$vhd`" maximum=800 type=expandable`nselect vdisk file=`"$vhd`"`nattach vdisk`ncreate partition primary`nformat fs=ntfs quick`nassign letter=V" | diskpart.exe | Out-Host
    try {
        $app = "V:\Play"
        Is "exit code" (Install-Setup "/D=$app") 0
        Assert-New
        $id = (Get-Svc).ProcessId
        # In the middle of the writing: the room that is left goes to another file.
        $p = Start-Process -FilePath $Setup -ArgumentList "/S", "/D=$app" -PassThru; [void]$p.Handle
        [void](Wait-For "the new files" { Test-Path -LiteralPath "$app\.new\Requirements" } 60)
        & fsutil.exe file createnew V:\fill ((Get-PSDrive V).Free - 1MB) | Out-Host
        $p.WaitForExit()
        Is "full while it writes, exit code" $p.ExitCode 20
        Is "leftovers" (Test-Path -LiteralPath "$app\.new") $false
        Is "exit code when it is full from the beginning" (Install-Setup "/D=$app") 20
        Is "the service was left alone" (Get-Svc).ProcessId $id
        Remove-Item V:\fill
        Assert-New
        Is "exit code" (Remove-Setup $app) 0
    } finally { "select vdisk file=`"$vhd`"`ndetach vdisk" | diskpart.exe | Out-Null }

    Case "a new PC, without anything"
    Rename-Item -LiteralPath $data "$name-kept"
    $app = "$env:ProgramFiles\$name"
    Is "exit code" (Install-Setup) 0
    Is "service" (Get-Svc).State "Running"
    Is "it waits for its setup" ([IO.File]::ReadAllText("$data\config.toml") -match "(?m)^initialized = false") $true
    Is "listening only here" ((Get-NetTCPConnection -LocalPort 4353 -State Listen).LocalAddress | Select-Object -Unique) "127.0.0.1"
    Is "exit code, with its data" (Remove-Setup $app "/PURGE") 0
    Is "its data" (Test-Path -LiteralPath $data) $false
} catch {
    $failed++
    Write-Host "FAIL  $_`n$($_.ScriptStackTrace)" -ForegroundColor Red
} finally {
    if ($failed) {
        # Nothing here is of a station: the films are test patterns and there is no token.
        foreach ($f in @($log) + @(Get-ChildItem "$data\logs" -Filter "*.log*" -ErrorAction SilentlyContinue | Sort-Object LastWriteTime | Select-Object -Last 1 | ForEach-Object { $_.FullName })) {
            if (Test-Path -LiteralPath $f) { Write-Host "--- $f"; Get-Content -LiteralPath $f -Tail 60 | Out-Host }
        }
    }
}
if ($failed) { throw "$failed checks failed" }
Write-Host "The installer installs, upgrades and removes" -ForegroundColor Green
