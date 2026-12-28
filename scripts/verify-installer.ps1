<#
.SYNOPSIS
    Really install, upgrade and remove PlayoutTranscode, silently, on a PC that may be thrown away.

.DESCRIPTION
    For the Windows runner of the CI. It installs the service under its real name, so it refuses to
    run where one is already, or where there is data of one, and anywhere else than in the CI without
    -ThrowAwayPC. What can be tried without installing is in test-installer.ps1.

    The film that 1.0.0 has taken in keeps its uuid, trims and sub-clip through every upgrade.
    The commands that the README gives to people are taken from there and run as they are.
    What an ordinary user may read is asked as one, who is made for this and deleted at the end.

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
# Previews and checks start by themselves after a start and after a trim, and then it would ask first.
function Wait-Quiet {
    for ($still = 0; $still -lt 6; $still++) {
        [void](Wait-For "FFmpeg to end" { -not (Get-Process ffmpeg, ffprobe -ErrorAction SilentlyContinue) } 180)
        Start-Sleep -Milliseconds 500
        if (Get-Process ffmpeg, ffprobe -ErrorAction SilentlyContinue) { $still = -1 }
    }
}
function Install-Setup([string[]]$with, [switch]$Now) {
    if (-not $Now) { Wait-Quiet }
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
# The two secrets of the notifications. Nothing is on, so nothing is sent.
function Set-Secrets {
    $body = @{ email = @{ host = "mail.invalid"; port = 587; security = "starttls"; user = "u"; from = "a@mail.invalid"; to = @("b@mail.invalid"); password = "not-a-real-one" }; webhook = @{ url = "https://hook.invalid/x"; secret = "not-a-real-one" } }
    $n = Invoke-RestMethod "$api/api/v2/notifications" -Method Put -ContentType "application/json" -Headers @{ "X-Confirm-Destructive" = "yes" } -Body ($body | ConvertTo-Json -Depth 5) -UseBasicParsing
    Is "they are set" "$($n.email.password_set) $($n.webhook.url_set) $($n.webhook.secret_set)" "True True True"
}
# Only the account of the service sees them, so it is asked as that one. Names, not what is in them.
function Get-SecretNames {
    $dir = "$env:SystemDrive\pt-names"; New-Item -ItemType Directory -Force $dir | Out-Null
    & icacls.exe $dir /grant "NT AUTHORITY\LocalService:(OI)(CI)M" /Q | Out-Null
    try {
        $act = New-ScheduledTaskAction -Execute "cmd.exe" -Argument "/c cmdkey.exe /list > $dir\now.txt 2>&1 & ren $dir\now.txt names.txt"
        Register-ScheduledTask "pt-names" -Action $act -Principal (New-ScheduledTaskPrincipal -UserId "NT AUTHORITY\LOCAL SERVICE" -LogonType ServiceAccount) -Force | Out-Null
        Start-ScheduledTask "pt-names"
        [void](Wait-For "the names" { Test-Path -LiteralPath "$dir\names.txt" } 60)
        ([regex]::Matches([IO.File]::ReadAllText("$dir\names.txt"), "PlayoutTranscode/[0-9a-f]{16}/(\w+)") | ForEach-Object { $_.Groups[1].Value } | Sort-Object -Unique) -join " "
    } finally { Unregister-ScheduledTask "pt-names" -Confirm:$false -ErrorAction SilentlyContinue; Remove-Item -LiteralPath $dir -Recurse -ErrorAction SilentlyContinue }
}
function Get-Assets { $a = Invoke-RestMethod "$api/api/v2/assets" -UseBasicParsing; $a }
function Get-Kept { (Get-Assets | Where-Object { $_.display_name -in "film", "part of it" } | Sort-Object uuid | ForEach-Object { "$($_.uuid) $($_.parent_uuid) $($_.trim_in_ms) $($_.trim_out_ms) $($_.duration_ms) $($_.status) $($_.current_path)" }) -join "`n" }
function New-Film($called, $seconds, $size) {
    & "$Ffmpeg\ffmpeg.exe" -v error -y -f lavfi -i "testsrc2=s=${size}:r=25:d=$seconds" -f lavfi -i "sine=d=$seconds" -c:v libx264 -preset ultrafast -c:a aac "$media\$called.mp4"
    if ($LASTEXITCODE) { throw "ffmpeg failed" }
    Move-Item "$media\$called.mp4" "$media\watch\$called.mp4"
}
# As the ordinary user: what of these can be read. Not one word of what is in them.
# From files: a command line for another user has room for 1024 letters.
function Get-Readable([string[]]$paths) {
    [IO.File]::WriteAllLines("$reader\paths.txt", $paths)
    [IO.File]::WriteAllText("$reader\read.ps1", @'
foreach ($p in [IO.File]::ReadAllLines("$PSScriptRoot\paths.txt")) {
    $can = try { [IO.File]::Open($p, "Open", "Read", "ReadWrite, Delete").Dispose(); "yes" } catch { if ("$_" -match "denied") { "no" } else { "lost" } }
    "$can $(Split-Path $p -Leaf)"
}
'@)
    (Start-AsUser "powershell.exe" "-NoProfile -ExecutionPolicy Bypass -File `"$reader\read.ps1`"").Out -join ", "
}
function Start-AsUser($exe, $with) {
    $p = Start-Process -FilePath $exe -ArgumentList $with -Credential $user -WorkingDirectory "$env:SystemDrive\" -PassThru -RedirectStandardOutput "$env:TEMP\user.out" -RedirectStandardError "$env:TEMP\user.err"
    [void]$p.Handle
    if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "$exe of the user does not end" }
    @{ Code = $p.ExitCode; Out = @([IO.File]::ReadAllLines("$env:TEMP\user.out") | Where-Object { $_ }); Err = [IO.File]::ReadAllText("$env:TEMP\user.err") }
}
# Clips, sidecars, the note of the registry, whatever there is: Aether and CasparCG open them as an ordinary user.
function Assert-OnAir($folder) {
    $files = @(Get-ChildItem -LiteralPath $folder -Recurse -File -Force | ForEach-Object { $_.FullName })
    Is "clips, sidecars and the note of the registry are there" (($files -match "\.(mxf|mov|mp4)$").Count -gt 0 -and ($files -match "\.json$").Count -gt 0 -and ($files -match "playouttranscode-registry").Count -gt 0) $true
    $can = Get-Readable $files
    Is "an ordinary user reads all $($files.Count) of $folder" $(if ($can -match "(^|, )(no|lost) ") { $can } else { "yes" }) "yes"
}
# The settings with all that stands beside them, and that the service still writes everything.
function Assert-Closed {
    $log = (Get-ChildItem -LiteralPath "$data\logs" -Filter "*.log*" | Sort-Object LastWriteTime | Select-Object -Last 1).FullName
    Copy-Item -LiteralPath "$data\config.toml" "$data\config.toml.tmp"
    Is "an ordinary user reads" (Get-Readable "$data\config.toml", "$data\config.toml.tmp", "$data\media_assets.db", "$data\logs\installer.log", $log) "no config.toml, no config.toml.tmp, no media_assets.db, yes installer.log, yes $(Split-Path $log -Leaf)"
    Remove-Item -LiteralPath "$data\config.toml.tmp"
    Is "and sees the names" ((Start-AsUser "cmd.exe" "/c dir /b `"$data`"").Out -contains "config.toml") $true
    Assert-OnAir "$media\target"
    Assert-Writes
}
# Settings, their copies, the database. The film and the file end as they were.
function Assert-Writes {
    $text = [IO.File]::ReadAllText("$data\config.toml")
    foreach ($seconds in 3, 2) {
        [void](Invoke-RestMethod "$api/api/config" -Method Put -ContentType "application/json" -Headers @{ "x-confirm-destructive" = "yes" } -Body "{`"ingestion`":{`"poll_secs`":$seconds}}" -UseBasicParsing)
        Is "saved from the page" ([IO.File]::ReadAllText("$data\config.toml") -match "(?m)^poll_secs = $seconds\b") $true
        $copies = @(Get-ChildItem -LiteralPath $data -Filter "config.*.bak.toml" | ForEach-Object { $_.FullName })
        $can = Get-Readable (@("$data\config.toml") + $copies)
        Is "an ordinary user after that, with $($copies.Count) copies" ($can -match "yes|lost" -or $can -notmatch "no config\.toml") $false
    }
    if ((Invoke-RestMethod "$api/api/health" -UseBasicParsing).version -ne "1.0.0") { Is "copies of the settings" ($copies.Count -gt 0) $true }
    $copies | Remove-Item
    [IO.File]::WriteAllText("$data\config.toml", $text)
    [void](Send-Json Put "/api/assets/$($film.uuid)/trim" @{ trim_in_ms = 1500; trim_out_ms = 5000 })
    Is "a trim is written" ((Get-Kept) -ne $kept) $true
    [void](Send-Json Put "/api/assets/$($film.uuid)/trim" @{ trim_in_ms = 1000; trim_out_ms = 5000 })
    Is "the films, their trims and sub-clips" (Get-Kept) $kept
}
# A command of the README, as a person types it in PowerShell. 0 if it went well, or 1, and what it said.
$readme = [IO.File]::ReadAllText("$PSScriptRoot\..\README.md").Replace("`r", "")
function Invoke-Written([string]$line, [switch]$Elsewhere) {
    if (-not $Elsewhere) { Is "in the README: $line" $readme.Contains($line) $true }
    $said = & powershell.exe -NoProfile -EncodedCommand ([Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes("`$ProgressPreference = 'SilentlyContinue'; $line; if (-not `$?) { exit 1 }"))) | Out-String
    @{ Code = $LASTEXITCODE; Said = $said }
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
$reader = "$env:SystemDrive\what the user runs"
$secret = "Aa1!" + [Guid]::NewGuid().ToString("N").Substring(0, 20)
$user = New-Object Management.Automation.PSCredential "$env:COMPUTERNAME\ptreader", (ConvertTo-SecureString $secret -AsPlainText -Force)
try {
    New-Item -ItemType Directory $reader | Out-Null
    New-LocalUser "ptreader" -Password $user.Password -AccountNeverExpires | Out-Null
    Add-LocalGroupMember -SID "S-1-5-32-545" -Member "ptreader"
    Case "1.0.0, as it installs itself, with a film"
    New-Item -ItemType Directory "$media\watch", "$media\target", $app, $data | Out-Null
    & icacls.exe $media /grant "NT AUTHORITY\LocalService:(OI)(CI)M" /T /Q | Out-Null
    foreach ($one in "watch", "target") {
        $line = [regex]::Match($readme, "icacls `"<$one folder>`" .*").Value
        Is "rights of the $one folder" (Invoke-Written -Elsewhere $line.Replace("<$one folder>", "$media\$one")).Code 0
        Is "they are there" ((& icacls.exe "$media\$one" | Out-String) -match "LOCAL SERVICE:\(OI\)\(CI\)\(M\)") $true
    }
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
    # So that a "no" further down is known to come from the installer.
    Is "with 1.0.0 an ordinary user reads" (Get-Readable "$data\config.toml", "$data\media_assets.db") "yes config.toml, yes media_assets.db"

    Case "1.0.0 after a power cut, when its number has gone to another program"
    Is "the program of the service" ((Invoke-Written -Elsewhere "sc.exe qc PlayoutTranscode").Said -match 'BINARY_PATH_NAME.*\\PlayoutTranscode\.exe"') $true
    # Its number is now the one of this process, which 1.0.0 is let look at. The services of Windows it is not.
    Add-Type -Namespace OfTheTest -Name Rights -MemberDefinition '
        [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
        [DllImport("advapi32.dll", SetLastError = true)] static extern bool SetKernelObjectSecurity(IntPtr what, uint part, byte[] rights);
        public static bool Open(byte[] rights) { return SetKernelObjectSecurity(GetCurrentProcess(), 4, rights); }'
    $all = New-Object Security.AccessControl.RawSecurityDescriptor "D:(A;;GA;;;WD)"
    $bytes = New-Object byte[] $all.BinaryLength
    $all.GetBinaryForm($bytes, 0)
    Is "1.0.0 may look at this process" ([OfTheTest.Rights]::Open($bytes)) $true
    Stop-Service $name
    [void](Wait-For "the end of the process" { -not (Get-Process $name -ErrorAction SilentlyContinue) })
    [IO.File]::WriteAllText("$data\playout-transcode.lock", "$PID")
    & sc.exe start $name | Out-Null
    Start-Sleep 5
    Is "it does not start" (Get-Svc).State "Stopped"
    # As in the notes for the station.
    Is "nothing of it runs" (Invoke-Written -Elsewhere "Get-Process PlayoutTranscode -ErrorAction SilentlyContinue").Said.Trim() ""
    Is "the file goes" (Invoke-Written -Elsewhere "Remove-Item `"C:\ProgramData\PlayoutTranscode\playout-transcode.lock`"").Code 0
    Is "it starts" (Invoke-Written -Elsewhere "Start-Service PlayoutTranscode").Code 0
    [void](Wait-For "1.0.0" { (Invoke-RestMethod "$api/api/health" -UseBasicParsing).version -eq "1.0.0" })

    Case "upgrade from 1.0.0"
    Is "exit code" (Install-Setup) 0
    Assert-New
    $copy = @(Get-ChildItem -LiteralPath "$data\backups" -Directory -Filter "upgrade-*")
    Is "copies of the data" $copy.Count 1
    Is "what is in it" ((Get-ChildItem -LiteralPath $copy[0].FullName | ForEach-Object { $_.Name }) -join " ") "config.toml media_assets.db"
    Assert-Closed

    Case "back to 1.0.0 with the folder closed, and forth"
    # Three times the same command, as somebody in a hurry does it.
    $back = "powershell -ExecutionPolicy Bypass -File `"$app\install.ps1`" -Action Previous"
    foreach ($to in "1.0.0", $version, "1.0.0") {
        Wait-Quiet
        $r = Invoke-Written $back
        Write-Host $r.Said
        Is "exit code" $r.Code 0
        Is "version" (Invoke-RestMethod "$api/api/health" -UseBasicParsing).version $to
        Assert-Closed
        if ($to -eq $version) { Assert-New }
    }

    Case "the install.ps1 of 1.0.0 has taken the service away, and then the new installer"
    Copy-Item -LiteralPath "$app\install.ps1.before" "$app\install.ps1"
    Is "it is the one of 1.0.0" (Get-FileHash -LiteralPath "$app\install.ps1").Hash (Get-FileHash -LiteralPath "$Baseline\install.ps1").Hash
    Wait-Quiet
    Write-Host (Invoke-Written $back).Said
    Is "a service is left" ([bool](Get-Svc)) $false
    Is "exit code" (Install-Setup) 0
    Assert-New
    Assert-Closed

    Case "a portable copy that an ordinary user opens on the same data"
    $r = Start-AsUser "$app\$name.exe" "--data-dir `"$data`" run --config `"$data\config.toml`""
    Is "it ends" $r.Code 1
    Is "and says why" ($r.Err -match "may not read .*config\.toml") $true
    Is "config.toml" (Get-FileHash -LiteralPath "$data\config.toml").Hash $config

    Case "the database comes back from its copy"
    Stop-Service $name
    [void](Wait-For "the end of the process" { -not (Get-Process $name -ErrorAction SilentlyContinue) })
    Remove-Item "$data\media_assets.db*"
    Copy-Item "$($copy[0].FullName)\media_assets.db*" $data
    Start-Service $name
    [void](Wait-For "the service" { Invoke-RestMethod "$api/api/health" -UseBasicParsing })
    Is "the films, their trims and sub-clips" (Get-Kept) $kept

    # After the one above: only the five newest copies stay.
    Case "from one 4 to the one before, and forth"
    Is "exit code" (Install-Setup) 0
    foreach ($way in "back", "forth") {
        Wait-Quiet
        $r = Invoke-Written "powershell -ExecutionPolicy Bypass -File `"$app\install.ps1`" -Action Previous"
        Is "$way, exit code" $r.Code 0
        Assert-New
    }
    Wait-Quiet
    # What the notes for the station say: right for every version of the installer.
    Is "with the folder, exit code" (Invoke-Written -Elsewhere "powershell -ExecutionPolicy Bypass -File `"C:\Program Files\PlayoutTranscode\install.ps1`" -Action Previous -InstallDir `"C:\Program Files\PlayoutTranscode`"").Code 0
    Assert-New

    Case "a new token"
    $text = [IO.File]::ReadAllText("$data\config.toml")
    $r = Invoke-Written "& `"$app\PlayoutTranscode.exe`" gen-token"
    $token = [regex]::Match($r.Said, "(?m)^\s*([A-Za-z0-9_-]{43})\s*$").Groups[1].Value
    Is "exit code" $r.Code 0
    Is "it is shown, and in the settings" ($token -and [IO.File]::ReadAllText("$data\config.toml").Contains($token)) $true
    Is "an ordinary user reads" (Get-Readable "$data\config.toml") "no config.toml"
    Is "start again" (Invoke-Written "Restart-Service PlayoutTranscode").Code 0
    [void](Wait-For "the service" { Invoke-RestMethod "$api/api/health" -UseBasicParsing })
    Is "without it" $(try { [void](Get-Assets); "open" } catch { [int]$_.Exception.Response.StatusCode }) 401
    Is "with it" @(Invoke-RestMethod "$api/api/v2/assets" -Headers @{ "X-Api-Token" = $token } -UseBasicParsing | ForEach-Object { $_ }).Count 2
    [IO.File]::WriteAllText("$data\config.toml", $text)
    Restart-Service $name
    [void](Wait-For "the service" { Get-Assets })
    Assert-New

    Case "upgrade from one 4 to the next"
    $id = (Get-Svc).ProcessId
    Is "exit code" (Install-Setup) 0
    Is "started again" ((Get-Svc).ProcessId -ne $id) $true
    Assert-New
    Assert-Closed

    Case "a service that somebody has given another account"
    # Its right to the folder comes from the installer alone: here everybody reads again, and nobody has given it more.
    $other = "NT AUTHORITY\NetworkService"
    & icacls.exe $data /inheritance:e | Out-Null
    & icacls.exe $media /grant "${other}:(OI)(CI)M" /T /Q | Out-Null
    # With the encrypted port open. Its key was made by the account of before, and every Aether knows it.
    $text = [IO.File]::ReadAllText("$data\config.toml")
    function Get-Tls { Wait-For "the encrypted port" { $t = Invoke-RestMethod "$api/api/v2/tls" -UseBasicParsing; if ($t.state -ne "off") { "$($t.state) $($t.error) $($t.fingerprint)" } } }
    [void](Send-Json Put "/api/v2/tls" @{ enabled = $true; port = 4354; bind_address = "127.0.0.1" })
    $tls = Get-Tls
    Is "the encrypted port is open" ($tls -match "^on  [0-9a-f]{64}$") $true
    Is "an ordinary user reads" (Get-Readable "$data\tls\identity.pem") "no identity.pem"
    function Set-Account($to) { Is "Windows changes the account" (Get-Svc | Invoke-CimMethod -MethodName Change -Arguments @{ StartName = $to; StartPassword = "" }).ReturnValue 0 }
    Set-Account $other
    Is "exit code" (Install-Setup) 0
    Is "account" "$((Get-Svc).StartName) $((Get-Svc).State)" "$other Running"
    Is "the same encrypted port" (Get-Tls) $tls
    Is "an ordinary user reads" (Get-Readable "$data\tls\identity.pem") "no identity.pem"
    Assert-Closed
    Set-Account "NT AUTHORITY\LocalService"
    Is "exit code" (Install-Setup) 0
    Is "and with the first account" (Get-Tls) $tls
    [IO.File]::WriteAllText("$data\config.toml", $text)
    Restart-Service $name
    [void](Wait-For "the service" { Get-Assets })
    Assert-New

    Case "while an encode is running"
    $began = Get-Date
    New-Film "long" 120 "1920x1080"
    $job = { $all = Invoke-RestMethod "$api/api/jobs" -UseBasicParsing; $all | Where-Object { $_.input_path -like "*\long.mp4" } }
    # One FFmpeg measures before the one that encodes, and in between there is none. So it is the
    # long one that counts, and it must be the same process afterwards: one that was started again is not.
    $encoder = { (Get-CimInstance Win32_Process -Filter "Name='ffmpeg.exe' AND ParentProcessId=$((Get-Svc).ProcessId)" | Where-Object { $_.CommandLine -match "libx264" }).ProcessId }
    [void](Wait-For "the encode" { $j = & $job; $j.phase -eq "encoding" -and $j.current_frame -gt 0 -and (& $encoder) })
    $try = { $j = & $job; "$($j.id) $($j.state) $($j.phase), attempt $($j.attempt)" }
    $id = (Get-Svc).ProcessId; $was = & $try; $process = & $encoder
    Is "exit code" (Install-Setup -Now) 10
    Is "the service was left alone" (Get-Svc).ProcessId $id
    Is "the encode was running all the time" (& $encoder) $process
    Is "and its job is the same" (& $try) $was
    Is "exit code with /YES" (Install-Setup "/YES" -Now) 0
    # The service of now has its own: it encodes again, and makes the previews after that.
    $left = { @(Get-CimInstance Win32_Process -Filter "Name='ffmpeg.exe'" | Where-Object { $_.ParentProcessId -ne (Get-Svc).ProcessId }).Count }
    Is "FFmpeg left from the version before" (& $left) 0
    Assert-New
    [void](Wait-For "the film that was interrupted" { Get-Assets | Where-Object { $_.display_name -eq "long" -and $_.status -eq "ready" } } 400)
    Is "FFmpeg left alone after the end" (& $left) 0
    [void](Wait-For "the previews of it" { Get-ChildItem -LiteralPath "$data\previews" -Recurse -File | Where-Object { $_.LastWriteTime -gt $began } } 120)
    Assert-Closed

    Case "a file is held open"
    $held = [IO.File]::Open("$app\web-ui\dist\index.html", "Open", "Read", "Read")
    Is "exit code" (Install-Setup) 21
    $held.Dispose()
    Assert-New
    Assert-Closed

    Case "media in the data folder, which the page refuses and a text editor does not"
    $r = try { [void](Invoke-RestMethod "$api/api/config" -Method Put -ContentType "application/json" -Headers @{ "x-confirm-destructive" = "yes" } -Body (@{ paths = @{ target_folder = "$data\films" } } | ConvertTo-Json) -UseBasicParsing); "taken" } catch { [int]$_.Exception.Response.StatusCode }
    Is "the page refuses it" ($r -in 400, 422) $true
    $text = [IO.File]::ReadAllText("$data\config.toml")
    Is "the folder is in the settings" $text.Contains("$media\target") $true
    Copy-Item -LiteralPath "$media\target" "$data\films" -Recurse -Force
    [IO.File]::WriteAllText("$data\config.toml", $text.Replace("$media\target", "$data\films"))
    Is "exit code" (Install-Setup) 0
    Is "the service" (Invoke-RestMethod "$api/api/health" -UseBasicParsing).version $version
    [IO.File]::WriteAllText("$data\films\of after the upgrade.mxf", "x")
    Assert-OnAir "$data\films"
    Is "an ordinary user reads" (Get-Readable "$data\config.toml") "no config.toml"
    [IO.File]::WriteAllText("$data\config.toml", $text)
    Remove-Item -LiteralPath "$data\films" -Recurse -Force
    Is "exit code" (Install-Setup) 0
    Assert-New
    Assert-Closed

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
    Is "secrets before there are any" (Get-SecretNames) ""
    Set-Secrets
    $config = (Get-FileHash -LiteralPath "$data\config.toml").Hash
    Is "exit code" (Remove-Setup $app) 0
    Is "the secrets stay" (Get-SecretNames) "email webhook"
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
    Is "an ordinary user reads" (Get-Readable "$data\config.toml", "$data\logs\installer.log") "no config.toml, yes installer.log"
    Is "listening only here" ((Get-NetTCPConnection -LocalPort 4353 -State Listen).LocalAddress | Select-Object -Unique) "127.0.0.1"

    Case "the service made by hand, and then all of it removed, as the README says"
    & sc.exe stop $name | Out-Null
    [void](Wait-For "the end of the process" { -not (Get-Process $name -ErrorAction SilentlyContinue) })
    & sc.exe delete $name | Out-Null
    [void](Wait-For "the end of the service" { -not (Get-Svc) })
    $lines = [regex]::Match($readme, "(?s)sc\.exe create PlayoutTranscode \^.*?restart/60000").Value
    [IO.File]::WriteAllText("$env:TEMP\by hand.cmd", "@echo off`r`n" + $lines.Replace("`n", "`r`n"))
    & "$env:TEMP\by hand.cmd" | Out-Host
    Remove-Item "$env:TEMP\by hand.cmd"
    Is "service line" (Get-Svc).PathName "`"$app\$name.exe`" service-run --data-dir `"$data`" --config `"$data\config.toml`""
    Is "after a crash" ([regex]::Matches((& sc.exe qfailure $name | Out-String), "RESTART -- Delay").Count) 3
    Start-Service $name
    [void](Wait-For "the service" { Invoke-RestMethod "$api/api/health" -UseBasicParsing })
    Set-Secrets
    Is "the secrets" (Get-SecretNames) "email webhook"
    $since = (Get-Date).AddSeconds(-1)
    [void](Invoke-Written "& `"$app\uninstall.exe`" /S /PURGE")
    [void](Wait-For "the end of its data" { -not (Test-Path -LiteralPath $data) })
    Is "service" ([bool](Get-Svc)) $false
    Is "the secrets are gone" (Get-SecretNames) ""
    $said = @(Get-WinEvent -FilterHashtable @{ LogName = "Application"; StartTime = $since } | Where-Object { $_.ProviderName -eq $name } | ForEach-Object { "$($_.Properties[0].Value)" })
    Is "and that is all it did" ($said -join ", ") "forget-secrets: done"
    [void](Wait-For "the end of the program" { -not (Test-Path -LiteralPath $app) } 30)
} catch {
    $failed++
    Write-Host "FAIL  $_`n$($_.ScriptStackTrace)" -ForegroundColor Red
} finally {
    Remove-LocalUser "ptreader" -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $reader -Recurse -ErrorAction SilentlyContinue
    Remove-Item "$env:TEMP\user.out", "$env:TEMP\user.err" -ErrorAction SilentlyContinue
    if ($failed) {
        # Nothing here is of a station: the films are test patterns and there is no token.
        foreach ($f in @($log) + @(Get-ChildItem "$data\logs" -Filter "*.log*" -ErrorAction SilentlyContinue | Sort-Object LastWriteTime | Select-Object -Last 1 | ForEach-Object { $_.FullName })) {
            if (Test-Path -LiteralPath $f) { Write-Host "--- $f"; Get-Content -LiteralPath $f -Tail 60 | Out-Host }
        }
    }
}
if ($failed) { throw "$failed checks failed" }
Write-Host "The installer installs, upgrades and removes" -ForegroundColor Green
