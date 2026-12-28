<#
.SYNOPSIS
    Installs, upgrades and removes PlayoutTranscode. PlayoutTranscode-Setup.exe runs this; so can a person, as administrator.

.DESCRIPTION
    Register    (no -Action) The files are in this folder already: make the service and start it.
    Check       What would be interrupted now. Changes nothing.
    Install     Put the files of -From in place of the ones in -InstallDir.
    Previous    Back to the version before the last upgrade, which is kept in <InstallDir>\previous.
                Once more is forth again. This file stays in its place for that: see Add-WayBack.
    Uninstall   Remove the service and the program. Settings, database, sidecars and media stay.
                With -Purge the settings, the database, their backups, the logs and the two secrets of the
                notifications go too. Never the media and their sidecars.

    An upgrade stops the service, moves the old files aside, moves the new ones in, and starts it.
    In between, with everything closed, the database and the settings are copied to backups\upgrade-<time>
    in the data folder. If anything in this goes wrong, also if the new version does not come up, the old files go back
    and the old version starts. If the PC goes down half way, the next run puts it right.

    The service runs `service-run`, the entry point of the Service Control Manager, and not `run`: that
    one is a console program, and its start fails with error 1053. The account is NT AUTHORITY\LocalService:
    it needs the media folders and nothing else. It cannot write under Program Files, so everything that
    changes is in %ProgramData%\PlayoutTranscode.

    The token is in config.toml, and Windows lets every user of the PC read what is in %ProgramData%. Every
    install and upgrade takes that away: see Close-Settings.

    Exit codes: 0 done. 10 something is running that has to be interrupted: again with -Yes. 20 not done, and
    nothing was changed. 21 not done, the version before is back. 22 not done, and a person has to look.
#>
[CmdletBinding()]
param(
    [ValidateSet("Register", "Check", "Install", "Previous", "Uninstall", "None")][string]$Action = "Register",
    # The folder that this file is in, if nothing is said.
    [string]$InstallDir = "",
    [string]$From = "",
    # Interrupt encodes, and go on while the channel may be on air.
    [switch]$Yes,
    [switch]$Purge,
    # For a window that asks. What the last question showed is kept in this file, and running again with it
    # is a yes to exactly that: for anything new the answer is 10 once more.
    [string]$Asked = "",
    [ValidateSet("en", "el")][string]$Language = "en",
    # The last message goes here too, for the window of the installer.
    [string]$Report = "",
    # How much room the new files need beside the old ones.
    [int]$NeedMB = 0,
    [int]$StopLimit = 90,
    [int]$StartLimit = 120
)
$ErrorActionPreference = "Stop"
# Not as a default up there: with -File, Windows PowerShell does not know it yet.
if (-not $InstallDir) { $InstallDir = $PSScriptRoot }
$Self = [IO.File]::ReadAllBytes($PSCommandPath)     # now: the file changes places while this works
$ServiceName = "PlayoutTranscode"
$Account = "NT AUTHORITY\LocalService"
$ExeName = "PlayoutTranscode.exe"
$OnlyOne = "Global\PlayoutTranscodeInstaller"
$KeepBackups = 5
$MoveTries = 30       # half a second each
$ForgetLimit = 10

# ---- Windows. The tests put their own in place of these. -----------------------------------------

function Get-Svc {
    $s = Get-CimInstance Win32_Service -Filter "Name='$ServiceName'"
    if ($s) { @{ State = $s.State; ProcessId = [int]$s.ProcessId; Path = $s.PathName; Account = $s.StartName
        # Down by an accident: Windows starts it again in a moment, or has given up. 1077 is "not started yet".
        Crashed = $s.State -eq "Stopped" -and $s.StartMode -eq "Auto" -and $s.ExitCode -notin 0, 1077 } }
}
function Send-SvcStop { & sc.exe stop $ServiceName | Out-Null }
function Send-SvcStart { & sc.exe start $ServiceName | Out-Null }
# Not waited for: Windows itself gives a program that says nothing 30 s.
function Send-SvcForget { $p = Start-Process sc.exe "start $ServiceName forget-secrets" -WindowStyle Hidden -PassThru; [void]$p.Handle; $p }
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
# PowerShell 7 has these somewhere else.
function Get-Rights($path) {
    $item = Get-Item -LiteralPath $path -Force
    if ($PSVersionTable.PSVersion.Major -gt 5) { [IO.FileSystemAclExtensions]::GetAccessControl($item, "Access") } else { $item.GetAccessControl("Access") }
}
function Set-Rights($path, $rights) {
    $item = Get-Item -LiteralPath $path -Force
    if ($PSVersionTable.PSVersion.Major -gt 5) { [IO.FileSystemAclExtensions]::SetAccessControl($item, $rights) } else { $item.SetAccessControl($rights) }
}
# Only the process that listens there can answer for the service.
function Get-PortOwners { Get-NetTCPConnection -State Listen -ErrorAction Stop | Where-Object { $_.LocalPort -eq (Get-Url).Split(":")[-1] } | ForEach-Object { [int]$_.OwningProcess } | Select-Object -Unique }
# So that the Event Viewer shows what the service writes there, and not that a description is missing.
# The DLL is of the .NET Framework, a part of Windows: its text for every number is just what was written.
$EventKey = "HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Application\$ServiceName"
function Add-EventSource {
    $dll = "$env:WINDIR\Microsoft.NET\Framework64\v4.0.30319\EventLogMessages.dll"
    if (-not (Test-Any $dll)) { Log "$dll is not here: the Event Viewer will show a line more"; return }
    New-Item -Path $EventKey -Force | Out-Null
    New-ItemProperty -Path $EventKey -Name EventMessageFile -PropertyType ExpandString -Value $dll -Force | Out-Null
    # Errors, warnings, information.
    New-ItemProperty -Path $EventKey -Name TypesSupported -PropertyType DWord -Value 7 -Force | Out-Null
}
function Remove-EventSource { if (Test-Path -Path $EventKey) { Remove-Item -Path $EventKey -Recurse } }
# What the service itself said about a start that failed.
function Get-Reason($since) {
    $e = Get-WinEvent -FilterHashtable @{ LogName = "Application"; StartTime = $since } -ErrorAction SilentlyContinue |
        Where-Object { $_.ProviderName -eq $ServiceName -and $_.Level -le 2 } | Select-Object -First 1
    if ($e) { Limit-Text "$($e.Properties[0].Value)" 700 }
}
# What it said when it was told to forget its secrets.
function Get-ForgetAnswer($since) {
    Get-WinEvent -FilterHashtable @{ LogName = "Application"; StartTime = $since } -ErrorAction SilentlyContinue |
        Where-Object { $_.ProviderName -eq $ServiceName } | ForEach-Object { "$($_.Properties[0].Value)" } | Where-Object { $_ -like "forget-secrets: *" } | Select-Object -First 1
}
function Get-LinkFolders { [Environment]::GetFolderPath("CommonDesktopDirectory"), (Join-Path ([Environment]::GetFolderPath("CommonPrograms")) $ServiceName) }

# ---- Small things --------------------------------------------------------------------------------

# The window of the installer shows 1000 characters. The log has everything.
function Limit-Text($text, $most) { if ($text.Length -gt $most) { $text.Substring(0, $most) + "..." } else { $text } }
function Say($en, $el) { if ($Language -eq "el") { $el } else { $en } }
function Log($text) {
    Write-Host $text
    if (-not $script:LogFile) { return }
    try { [IO.File]::AppendAllText($script:LogFile, "$(Get-Date -Format s)  $text`r`n") } catch { }
}
function Stop-With([int]$code, $text) { $e = New-Object Exception $text; $e.Data["code"] = $code; throw $e }
function Test-Any($path) { Test-Path -LiteralPath $path }
function Wait-Try([scriptblock]$do) {
    for ($try = 1; ; $try++) { try { & $do; return } catch { if ($try -ge $MoveTries) { throw }; Start-Sleep -Milliseconds 500 } }
}
function Remove-Tree($path) { Wait-Try { if (Test-Any $path) { Remove-Item -LiteralPath $path -Recurse -Force } } }
# Never a folder, whatever the name turns out to be.
function Remove-One($file) { Wait-Try { if ([IO.File]::Exists($file)) { Remove-Item -LiteralPath $file -Force } } }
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
            if ($try -ge $MoveTries) { throw (Say "$from could not be moved. Is something in it open? ($($_.Exception.InnerException.Message))" "Το $from δεν μετακινήθηκε. Μήπως κάτι μέσα του είναι ανοιχτό; ($($_.Exception.InnerException.Message))") }
            Start-Sleep -Milliseconds 500
        }
    }
}

# ---- Where everything is -------------------------------------------------------------------------

function Get-Program($line) { if ($line -match '^\s*"([^"]+)"' -or $line -match '^\s*(.+?\.exe)') { $Matches[1] } }
# From the service that is there, whoever made it. The rules without --data-dir are those of src/paths.rs.
function Read-Places {
    $script:Svc = Get-Svc
    $exe = Join-Path $InstallDir $ExeName; $data = ""; $config = ""
    if ($script:Svc) {
        $line = $script:Svc.Path
        $program = Get-Program $line; if ($program) { $exe = $program }
        if ($line -match '--data-dir[ =]+(?:"([^"]+)"|(\S+))') { $data = "$($Matches[1])$($Matches[2])" }
        if ($line -match '--config[ =]+(?:"([^"]+)"|(\S+))') { $config = "$($Matches[1])$($Matches[2])" }
    }
    if (-not $data) { $data = [Environment]::GetEnvironmentVariable("PLAYOUT_TRANSCODE_DATA", "Machine") }
    if (-not $data) {
        $dir = Split-Path $exe
        $under = $dir -split '[\\/]' | Where-Object { $_.Trim() -in "Program Files", "Program Files (x86)", "ProgramFiles" }
        # A new one never keeps its data beside the program, wherever that is.
        $data = if ($under -or -not $script:Svc) { Join-Path $env:ProgramData $ServiceName } else { $dir }
    }
    # A \ at the end would escape the quote after it.
    $data = $data.TrimEnd("\"); if ($data.EndsWith(":")) { $data += "\." }
    if (-not $config) { $config = [IO.Path]::Combine($data, "config.toml") }   # not Join-Path: its drive may be away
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
# Of the service, and not of a copy that somebody has opened from another folder on the same port.
function Get-Health {
    try {
        # A Windows that cannot say who listens is no reason to turn a good version back.
        $owners = $null; try { $owners = @(Get-PortOwners) } catch { Log "Windows does not say who listens: $($_.Exception.Message)" }
        if ($null -ne $owners -and (Get-Svc).ProcessId -notin $owners) { return }
        $r = [Net.WebRequest]::Create("$(Get-Url)/api/health"); $r.Timeout = 3000; $r.Proxy = $null
        $answer = $r.GetResponse()
        try { $h = (New-Object IO.StreamReader $answer.GetResponseStream()).ReadToEnd() | ConvertFrom-Json } finally { $answer.Dispose() }
        if ($h.service -eq $ServiceName) { $h }
    } catch { }
}

# ---- Who can read the settings -------------------------------------------------------------------

$Everybody = '^S-1-(1-0|2-0|5-4|5-11|5-32-545|5-32-546)$|-513$'    # Everyone, Users, whoever has logged on, guests
# Not a word more than these: a clip can have any name.
$Ours = '\.toml|^config(\.(bak|old|txt))?$|^media_assets\.db|^toolchain-hashes\.json|^hardware-test\.(json|tmp)$|^playout-transcode\.lock$'
$Sid = [Security.Principal.SecurityIdentifier]
function Get-Sid($account) {
    if (-not $account -or $account -eq "LocalSystem") { return $Sid::new("S-1-5-18") }
    [Security.Principal.NTAccount]::new(($account -replace '^\.\\', "$env:COMPUTERNAME\")).Translate($Sid)
}
function Get-Rules($rights, [bool]$given) { $rights.GetAccessRules($given, -not $given, $Sid) }
function New-Rule($who, $what, $under) { [Security.AccessControl.FileSystemAccessRule]::new($who, $what, $under, "None", "Allow") }
# Before anything is closed: a run that is cut short must not leave the service outside.
function Add-Owners($path, $service, $under) {
    $rights = Get-Rights $path
    $rights.AddAccessRule((New-Rule $service "Modify" $under))
    foreach ($id in "S-1-5-18", "S-1-5-32-544") { $rights.AddAccessRule((New-Rule ($Sid::new($id)) "FullControl" $under)) }
    Set-Rights $path $rights
}
# What everybody has from the folder above goes. All the rest that comes from there stays, and so does
# whatever somebody has given here, to whomever.
function Close-One($path, [switch]$ByItself) {
    $rights = Get-Rights $path
    $from = @(Get-Rules $rights $false)
    $open = @($from | Where-Object { $_.IdentityReference.Value -match $Everybody -and $_.AccessControlType -eq "Allow" })
    # By itself: also when the folder is closed now. It can be opened again.
    if ($open -or $ByItself) {
        $rights.SetAccessRuleProtection($true, $false)
        foreach ($rule in $from) { if ($open -notcontains $rule) { $rights.AddAccessRule($rule) } }
        # The names in a folder stay visible, and those of the folders in it.
        if (Test-Path -LiteralPath $path -PathType Container) { $rights.AddAccessRule((New-Rule ($Sid::new("S-1-5-32-545")) "ReadAndExecute" "ContainerInherit")) }
    }
    # Also when nothing changes: it reaches the files that a run which was cut short has not.
    Set-Rights $path $rights
}
# Where a folder really is, through links, short names and drives that stand for something else. One that is
# not there yet is where the folder above it is. Nothing, if Windows does not say.
function Get-RealPath($path) {
    if (-not ("PlayoutTranscode.Paths" -as [type])) {
        # The compiler looks for System.dll in the current folder first, and the setup has one there that is its own.
        $where = [Environment]::CurrentDirectory
        [Environment]::CurrentDirectory = $env:SystemRoot
        try { Add-Type -Namespace PlayoutTranscode -Name Paths -MemberDefinition '
            [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern Microsoft.Win32.SafeHandles.SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr security, uint how, uint flags, IntPtr template);
            [DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern uint GetFinalPathNameByHandleW(Microsoft.Win32.SafeHandles.SafeFileHandle file, System.Text.StringBuilder path, uint room, uint flags);'
        } finally { [Environment]::CurrentDirectory = $where }
    }
    $path = $path.Replace("/", "\") -replace '^\\\\[?.]\\UNC\\', '\\' -replace '^\\\\[?.]\\', ''
    if ($path -notmatch '^([A-Za-z]:\\|\\\\[^\\]+\\[^\\]+)') { return }
    $path = [IO.Path]::GetFullPath($path); $rest = ""
    # Once, and not for every folder of it: a NAS that is off takes seconds to not answer.
    if (-not (Test-Any ([IO.Path]::GetPathRoot($path)))) { return }
    while ($path) {
        $folder = [PlayoutTranscode.Paths]::CreateFileW($path, 0, 7, [IntPtr]::Zero, 3, 0x02000000, [IntPtr]::Zero)
        try {
            if (-not $folder.IsInvalid) {
                # The volume by its number, because it can have more than one letter. Another PC has none.
                foreach ($how in 1, 0) {
                    $real = New-Object Text.StringBuilder 32768
                    $long = [PlayoutTranscode.Paths]::GetFinalPathNameByHandleW($folder, $real, 32768, $how)
                    if ($long -gt 0 -and $long -lt 32768) { return $real.ToString().TrimEnd("\") + $rest }
                }
                return
            }
        } finally { $folder.Dispose() }
        if (Test-Any $path) { return }
        $rest = "\" + [IO.Path]::GetFileName($path.TrimEnd("\")) + $rest
        $path = [IO.Path]::GetDirectoryName($path.TrimEnd("\"))
    }
}
# Aether and CasparCG open the clips as an ordinary user, and no clip may stop opening because of an upgrade.
# So: is one of the media folders in the data folder, or around it? The page refuses that, a person with a text
# editor does not. What is not understood here counts as "perhaps".
function Find-MediaInside($data) {
    if (-not (Test-Any $script:ConfigPath)) { return }
    $base = Get-RealPath $data
    if (-not $base) { return @{ Why = "Windows does not say where $data really is" } }
    $text = ([IO.File]::ReadAllLines($script:ConfigPath) | Where-Object { $_ -notmatch '^\s*#' }) -join "`n"
    $perhaps = if ($text -match '"[^"\n]*\\u[^"\n]*"[ \t]*[.=]') { @{ Why = "a name in the settings is written in a way that is not understood" } }
    foreach ($key in [regex]::Matches($text, '(?<![\w-])(watch_folder|target_folder|path)["'']?[ \t]*=[ \t]*')) {
        $what = $key.Groups[1].Value
        $value = [regex]::Match($text.Substring($key.Index + $key.Length), '^(?!"""|'''''')(?:"((?:[^"\\\n]|\\.)*)"|''([^''\n]*)'')')
        if (-not $value.Success) { $perhaps = @{ Why = "$what in the settings is not understood" }; continue }
        $path = if ($value.Groups[1].Success) { [regex]::Unescape($value.Groups[1].Value) } else { $value.Groups[2].Value }
        if (-not $path.Trim()) { continue }
        $real = Get-RealPath $path.Trim()
        if (-not $real) { $perhaps = @{ Why = "it cannot be seen where $path is" }; continue }
        if ("$real\".StartsWith("$base\", "OrdinalIgnoreCase") -or "$base\".StartsWith("$real\", "OrdinalIgnoreCase")) { return @{ Inside = $true; Why = "$path is a folder of the media" } }
        # A share of this PC under its name in the network can be any folder of it.
        if ($real -match '^\\\\\?\\UNC\\([^\\]+)') {
            $there = @([Net.Dns]::GetHostAddresses($Matches[1])); $here = @([Net.Dns]::GetHostAddresses($env:COMPUTERNAME))
            if ($there | Where-Object { [Net.IPAddress]::IsLoopback($_) -or $here -contains $_ }) { $perhaps = @{ Why = "$path is a share of this PC" } }
        }
    }
    $perhaps
}
function Test-Own($data) { $data.FullName.TrimEnd("\") -eq (Join-Path $env:ProgramData $ServiceName) -and -not ($data.Attributes -band [IO.FileAttributes]::ReparsePoint) }
# Before the service stops: a folder in a network that does not answer takes 20 s and more, each. With the
# settings it is the answer for, and nothing if there is nothing to ask yet.
function Get-SettingsHash { if (Test-Any $script:ConfigPath) { try { (Get-FileHash -LiteralPath $script:ConfigPath).Hash } catch { "it cannot be read" } } }
function Get-MediaAnswer {
    $data = Get-Item -LiteralPath $script:DataDir -Force -ErrorAction SilentlyContinue
    if (-not $data -or -not (Test-Own $data) -or -not (Test-Any $script:ConfigPath)) { return }
    try {
        $settings = Get-SettingsHash
        @{ Settings = $settings; Media = Find-MediaInside $data.FullName }
    } catch { @{ Settings = $settings; Media = @{ Why = "the settings are not understood ($($_.Exception.Message))" } } }
}
# The folder, and not the file: what is saved, copied or put back there later is closed like the rest.
# Only our own one, and only if no media are in it. In a folder of somebody else, or beside the program, only
# the settings are closed. Nothing in here stops an upgrade. With an answer from before it asks nobody.
function Close-Settings($answer) {
    try {
        $now = Get-Svc
        $service = Get-Sid $(if ($now) { $now.Account } else { $Account })
        $data = Get-Item -LiteralPath $script:DataDir -Force
        $link = [IO.FileAttributes]::ReparsePoint
        $own = Test-Own $data
        if (-not $answer) { $answer = Get-MediaAnswer }
        elseif ($own) {
            # Somebody has saved others while this was going on. Not asked again, with the service down.
            $hash = Get-SettingsHash
            if (-not $hash) { $answer = @{} } elseif ($hash -ne $answer.Settings) { $answer = @{ Media = @{ Why = "the settings were changed during the upgrade" } } }
        }
        $media = if ($own -and $answer) { $answer.Media }
        $whole = $own -and -not $media
        if ($whole) {
            Add-Owners $data.FullName $service "ContainerInherit, ObjectInherit"
            # The folders in it stay as they were, with the logs and whatever a person keeps there. So does a file
            # that is not ours: it can be a clip of the time when the media were here.
            $open = @(Get-Rules (Get-Rights $data.FullName) $false | Where-Object { $_.IdentityReference.Value -match $Everybody -and $_.InheritanceFlags })
            if ($open) {
                foreach ($item in Get-ChildItem -LiteralPath $data.FullName -Force | Where-Object { -not ($_.Attributes -band $link) -and ($_.PSIsContainer -or $_.Name -notmatch $Ours) }) {
                    # One that lets nobody change its rights keeps them also when the folder closes.
                    try {
                        $rights = Get-Rights $item.FullName
                        foreach ($rule in @(Get-Rules $rights $false | Where-Object { $_.IdentityReference.Value -match $Everybody })) { $rights.AddAccessRule($rule) }
                        Set-Rights $item.FullName $rights
                    } catch { Log "The rights of $($item.FullName) were left alone: $($_.Exception.Message)" }
                }
            }
            Close-One $data.FullName
        }
        $folder = [IO.Path]::GetDirectoryName($script:ConfigPath)
        if (-not $whole -or $folder.TrimEnd("\") -ne $data.FullName.TrimEnd("\")) {
            $files = @($script:ConfigPath, [IO.Path]::ChangeExtension($script:ConfigPath, "toml.tmp") | Where-Object { Test-Any $_ })
            $files += @(Get-ChildItem -LiteralPath $folder -File -Force -Filter "config.*.bak.toml" -ErrorAction SilentlyContinue | ForEach-Object { $_.FullName })
            foreach ($file in $files) { Add-Owners $file $service "None"; Close-One $file -ByItself }
            $why = if ($media) { $media.Why } else { "$folder is not a folder of the service alone" }
            if ($files) { Log "Only the settings were closed now, and not $folder with everything in it: $why. A config.toml that somebody puts there from a copy is open again, until this runs again." }
        }
        # The key of the encrypted port lets in nobody but the account that made it. After a change of the account
        # every Aether would have to pair again. Not through a link: what it stands for is not ours.
        $tls = Join-Path $data.FullName "tls"; $key = Join-Path $tls "identity.pem"
        try {
            if ((Test-Any $key) -and -not ($tls, $key | Where-Object { (Get-Item -LiteralPath $_ -Force).Attributes -band $link })) { Add-Owners $key $service "None"; Close-One $key -ByItself }
        } catch { Log "The service may not be able to read $($key): $($_.Exception.Message)" }
        # Media that came after an earlier upgrade had closed it, by hand. Not for a "perhaps": a NAS that is off
        # would open the database to everybody.
        if ($media) {
            $rights = Get-Rights $data.FullName
            $names = @(Get-Rules $rights $true | Where-Object { $_.IdentityReference.Value -eq "S-1-5-32-545" -and $_.InheritanceFlags -eq "ContainerInherit" })
            if ($rights.AreAccessRulesProtected -and $names -and -not $media.Inside) {
                Log "$($data.FullName) was closed by an earlier upgrade and stays closed. If the media are in it, Aether and CasparCG cannot open them: move them out of it."
            } elseif ($rights.AreAccessRulesProtected -and $names) {
                foreach ($rule in $names) { $rights.RemoveAccessRuleSpecific($rule) }
                $rights.SetAccessRuleProtection($false, $false)
                Set-Rights $data.FullName $rights
                Log "$($data.FullName) is open again for everybody, because the media are in it."
            }
        }
        if (Test-Any $script:ConfigPath) {
            $still = @((Get-Rights $script:ConfigPath).GetAccessRules($true, $true, $Sid) | Where-Object { $_.IdentityReference.Value -match $Everybody -and $_.AccessControlType -eq "Allow" -and ($_.FileSystemRights -band 1) })
            if ($still) { Log "Every user of this PC can still read $($script:ConfigPath): somebody has given that right here, and it was not taken away." }
            else { Log "$($script:ConfigPath) can be read by the administrators and the service, and not by every user of this PC." }
        }
    } catch { Log "The settings could not be closed. Every user of this PC may be able to read them, with the token: $($_.Exception.Message)" }
}

# ---- What is running -----------------------------------------------------------------------------

function Get-Busy {
    $programs = @(Get-Programs)
    if ($script:Svc -and $script:Svc.ProcessId) {
        $n = @($programs | Where-Object { $_.Parent -eq $script:Svc.ProcessId -and $_.Name -match '^ff(mpeg|probe)\.exe$' }).Count
        if ($n) { @{ Kind = "encode"; Text = Say "- FFmpeg is working on a file. That file starts again from its beginning afterwards." "- Το FFmpeg δουλεύει ένα αρχείο. Το αρχείο αυτό θα ξαναρχίσει μετά από την αρχή." } }
    }
    $health = if ($script:Svc -and $script:Svc.State -ne "Stopped") { Get-Health }
    $air = if ($health) { $health.air_guard }
    $player = $programs | Where-Object { $_.Name -match '^(casparcg|aether|playout_app)' } | Select-Object -First 1
    if ($air -and $air.on_air) { @{ Kind = "air"; Text = Say "- Aether says that it is on air." "- Ο Aether λέει ότι είναι στον αέρα." } }
    # Older versions do not say how old the last word of Aether is, and then it does not count.
    elseif ($player -and -not ($air -and $air.off_air_now)) {
        @{ Kind = "maybe air"; Text = Say "- $($player.Name) is running on this PC, and it is not known if it is on air." "- Σε αυτό το PC τρέχει το $($player.Name), και δεν είναι γνωστό αν είναι στον αέρα." }
    }
}
function Assert-Quiet {
    $why = @(Get-Busy)
    $known = @(if ($Asked -and (Test-Any $Asked)) { [IO.File]::ReadAllLines($Asked) })
    # What has ended since is forgotten: if it comes back, it is new.
    if ($Asked) { [IO.File]::WriteAllLines($Asked, [string[]]@($why | ForEach-Object { $_.Kind })) }
    if (-not $why) { return }
    $text = ($why | ForEach-Object { $_.Text }) -join "`r`n"
    if ($Yes -or -not ($why | Where-Object { $_.Kind -notin $known })) { Log "Going on, as asked, although:`r`n$text"; return }
    Stop-With 10 $text
}
# A copy that somebody started by hand holds the database, and the service would not start beside it.
function Assert-NoOther {
    $mine = if ($script:Svc) { $script:Svc.ProcessId } else { 0 }
    $other = Get-Programs | Where-Object { $_.Path -and $_.Id -ne $PID -and $_.Id -ne $mine -and ($mine -eq 0 -or $_.Parent -ne $mine) -and $_.Name -eq $ExeName -and
        $_.Path.StartsWith("$InstallDir\", "OrdinalIgnoreCase") } | Select-Object -First 1
    if ($other) { Stop-With 20 (Say "$($other.Path) was started by hand and is still open (process $($other.Id)). Close it first." "Το $($other.Path) άνοιξε με το χέρι και τρέχει ακόμη (διεργασία $($other.Id)). Κλείσε το πρώτα.") }
}

function Get-FreeMB($dir) { try { (New-Object IO.DriveInfo ([IO.Path]::GetPathRoot($dir))).AvailableFreeSpace / 1MB } catch { [double]::MaxValue } }
function Assert-Room {
    $free = Get-FreeMB $InstallDir
    if ($free -lt $NeedMB) { Stop-With 20 (Say "The disk of $InstallDir has $([int]$free) MB free, and $NeedMB are needed. Nothing was changed." "Ο δίσκος του $InstallDir έχει $([int]$free) MB ελεύθερα, και χρειάζονται $NeedMB. Δεν άλλαξε τίποτα.") }
}

# Before the service stops. The copy itself is made after that, and there it counts again.
function Assert-RoomForCopy {
    $need = 20 + (Get-DbFiles | ForEach-Object { (Get-Item -LiteralPath $_ -Force).Length } | Measure-Object -Sum).Sum / 1MB
    $free = Get-FreeMB $script:DataDir
    if ($free -lt $need) { Stop-With 20 (Say "The disk of $script:DataDir has $([int]$free) MB free, and the copy of the database needs $([int]$need). Nothing was changed." "Ο δίσκος του $script:DataDir έχει $([int]$free) MB ελεύθερα, και το αντίγραφο της βάσης χρειάζεται $([int]$need). Δεν άλλαξε τίποτα.") }
}
function Get-DbFiles { "media_assets.db", "media_assets.db-wal", "media_assets.db-shm" | ForEach-Object { Join-Path $script:DataDir $_ } | Where-Object { Test-Any $_ } }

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
function Get-PortNote {
    $id = try { Get-PortOwners | Where-Object { $_ -ne (Get-Svc).ProcessId } | Select-Object -First 1 } catch { }
    if ($id) { ". Port $((Get-Url).Split(":")[-1]) is taken by $((Get-Process -Id $id -ErrorAction SilentlyContinue).Name) (process $id)" }
}
# Returns why not, or nothing.
function Start-AndWait {
    $began = (Get-Date).AddSeconds(-1)
    Send-SvcStart
    $until = (Get-Date).AddSeconds($StartLimit); $down = 0
    while ((Get-Date) -lt $until) {
        Start-Sleep -Milliseconds 500
        $state = (Get-Svc).State
        if ($state -eq "Stopped") { 
            if (++$down -lt 4) { continue }
            $reason = Get-Reason $began
            return $(if ($reason) { $reason } else { "it stopped by itself. The reason is in $(Join-Path $script:DataDir 'logs')" }) + (Get-PortNote)
        }
        $down = 0
        # One that is stopping can still answer.
        if ($state -ne "Running") { continue }
        $h = Get-Health
        if ($h) {
            Log "Version $($h.version) answers at $(Get-Url)"
            if ($h.ingest_error) { Log "It says: $($h.ingest_error)" }
            return
        }
    }
    "it did not answer at $(Get-Url) in $StartLimit seconds$(Get-PortNote)"
}
# It was asked to stop and did not in time. It may still do it, and then nobody would start it.
function Resume-AfterStop {
    $until = (Get-Date).AddSeconds($StartLimit); $steady = 0
    while ((Get-Date) -lt $until) {
        $state = (Get-Svc).State
        if ($state -eq "Stopped") { return Start-AndWait }
        # It has not taken the request at all.
        if ($state -eq "Running" -and (Get-Health)) { if (++$steady -ge 10) { return } } else { $steady = 0 }
        Start-Sleep -Milliseconds 500
    }
    "it is still stopping"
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

# .old holds what was moved out of the way, and .moving in it says how to undo that. The note is there
# from before the first move until the new version has answered: where the files came from, a line for
# each (was there one before? 1/0), how the service started before (S), and an end, so that half a note is
# not taken for a whole one.
$OldDir = { Join-Path $InstallDir ".old" }
$Note = { Join-Path (& $OldDir) ".moving" }

function Write-Note([string[]]$lines) {
    $s = [IO.File]::Create("$(& $Note).new")
    try {
        $bytes = [Text.Encoding]::UTF8.GetBytes(($lines -join "`n") + "`nend")
        $s.Write($bytes, 0, $bytes.Length)
        # On the disk itself before the first file moves.
        $s.Flush($true)
    } finally { $s.Dispose() }
    [IO.File]::Move("$(& $Note).new", (& $Note))
}

function Switch-Files($from) {
    $old = & $OldDir
    # What is in there would be taken for the version of now.
    if (Test-Any $old) { throw "$old is still there" }
    New-Item -ItemType Directory -Force $InstallDir, $old | Out-Null
    # The program last: whatever starts before that is still the old one, whole.
    $names = @(Get-ChildItem -LiteralPath $from -Force | Sort-Object { $_.Name -eq $ExeName }, Name | ForEach-Object { $_.Name })
    Write-Note @($from; $names | ForEach-Object { "$([int](Test-Any (Join-Path $InstallDir $_)))|$_" }; "S|$($script:Svc.Path)")
    foreach ($name in $names) {
        $new = Join-Path $from $name; $here = Join-Path $InstallDir $name; $aside = Join-Path $old $name
        if (-not (Test-Any $here)) { Move-Any $new $here }
        elseif ($name -eq $ExeName) { Move-Any $new $here $aside }
        else { Move-Any $here $aside; Move-Any $new $here }
    }
}
# An upgrade into a folder without a program, cut short when the service started from here already. Before the
# files here go, the service starts from its old folder again, where all is as it was. If that one is gone, the
# new version stays: the service starts from here only after the last file has come.
function Undo-Place {
    $lines = [IO.File]::ReadAllText((& $Note)) -split "`n"
    if ($lines[-1] -ne "end" -or $lines -notcontains "0|$ExeName") { return }
    $here = Join-Path $InstallDir $ExeName
    $was = "$($lines | Where-Object { $_ -like "S|*" } | Select-Object -First 1)" -replace '^S\|', ''
    if (-not $script:Svc -or (Get-Program $script:Svc.Path) -ne $here -or $was -eq $script:Svc.Path) { return }
    $program = Get-Program $was
    if ($program -and (Test-Any $program)) {
        Log "The service starts from $(Split-Path $program) again"
        Set-SvcPath $was
        $script:Svc.Path = $was; $script:Back = Split-Path $program
    } elseif (Test-Any $here) {
        Log "There is no other version than the new one here, and it stays"
        Complete-Switch
        $script:Kept = $true
    }
}
# Can be stopped at any point and run again. What goes back is what is there to go back, and not what a
# note says: the note only tells which files are new.
function Undo-Switch {
    $old = & $OldDir
    if (-not (Test-Any (& $Note))) { return }
    $from, $lines = [IO.File]::ReadAllText((& $Note)) -split "`n"
    if (-not $lines -or $lines[-1] -ne "end") { Log "The note of what was moved is damaged. The old files go back all the same"; $from = ""; $lines = @() }
    $bin = Join-Path $old ".undone"
    Remove-Tree $bin
    # On the way back to the version before: that one is kept.
    if ($from -and (Split-Path $from -Leaf) -eq "previous" -and (Test-Any $from)) { $bin = $from } else { New-Item -ItemType Directory $bin | Out-Null }
    foreach ($name in Get-ChildItem -LiteralPath $old -Force | Where-Object { $_.Name -notin ".moving", ".moving.new", ".undone" } | ForEach-Object { $_.Name }) {
        $here = Join-Path $InstallDir $name; $aside = Join-Path $old $name; $out = Join-Path $bin $name
        if (-not (Test-Any $here)) { Move-Any $aside $here }
        elseif ($name -eq $ExeName) { Move-Any $aside $here $out }
        else { Move-Any $here $out; Move-Any $aside $here }
    }
    foreach ($line in $lines) {
        if ($line -match '^0\|(.+)$' -and (Test-Any (Join-Path $InstallDir $Matches[1]))) { Move-Any (Join-Path $InstallDir $Matches[1]) (Join-Path $bin $Matches[1]) }
    }
    Remove-Item -LiteralPath (& $Note)
    Clear-Old
}
# With no note, .old is either the whole version before, or what an undo has left.
function Clear-Old {
    $old = & $OldDir; $previous = Join-Path $InstallDir "previous"
    if (-not (Test-Any $old)) { return }
    try {
        if (Test-Any (Join-Path $old $ExeName)) { Remove-Tree $previous; Move-Any $old $previous } else { Remove-Tree $old }
    } catch { Log "$old could not be put away: $($_.Exception.Message)" }
}
function Complete-Switch {
    if (Test-Any (& $Note)) { Remove-Item -LiteralPath (& $Note) }
    Clear-Old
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

# ---- The data ------------------------------------------------------------------------------------

# With the service stopped. What the database has not taken in yet is in its -wal. The settings go
# without their secrets: a copy is easier to come by than the original, and nobody remembers it.
# The daily backups of the service are in the same folder, and it counts and deletes only its own.
# A comment can hold an old one, and a table on one line or a text of many lines is left out whole.
function Hide-Secrets([string[]]$lines) {
    $until = ""
    foreach ($line in $lines) {
        if ($until) { if ($line.Contains($until)) { $until = "" }; continue }
        if ($line -notmatch 'token|password|secret|credential|api_?key') { $line; continue }
        if ($line -match '^\s*([\w.\-"'']*(?:token|password|secret|credential|api_?key)[\w.\-"'']*)\s*=\s*(.*)$') { "$($Matches[1]) = `"`"  # not copied"; $value = $Matches[2] } else { "# a line with a secret was here"; $value = $line }
        foreach ($q in '"""', "'''") { if (([regex]::Matches($value, $q)).Count -eq 1) { $until = $q } }
    }
}
function Backup-Data {
    $files = @(Get-DbFiles | Split-Path -Leaf)
    if (-not $files -and -not (Test-Any $script:ConfigPath)) { return }
    $all = Join-Path $script:DataDir "backups"
    while (Test-Any ($to = Join-Path $all "upgrade-$(Get-Date -Format yyyyMMdd-HHmmss)")) { Start-Sleep -Milliseconds 200 }
    try {
        New-Item -ItemType Directory -Force $all | Out-Null
        Get-ChildItem -LiteralPath $all -Directory -Filter "upgrade-*.part" | ForEach-Object { Remove-Tree $_.FullName }
        New-Item -ItemType Directory "$to.part" | Out-Null
        foreach ($name in $files) { Copy-Any (Join-Path $script:DataDir $name) (Join-Path "$to.part" $name) }
        # After the last one is copied: they belong together, and one alone can be right and of another moment.
        if ("$(Get-DbFiles | Split-Path -Leaf)" -ne "$files") { throw "the database is in use" }
        foreach ($name in $files) {
            if ((Get-FileHash -LiteralPath (Join-Path $script:DataDir $name)).Hash -ne (Get-FileHash -LiteralPath (Join-Path "$to.part" $name)).Hash) { throw "$name is not the same in the copy" }
        }
        if (Test-Any $script:ConfigPath) {
            [IO.File]::WriteAllLines((Join-Path "$to.part" "config.toml"), [string[]]@(Hide-Secrets ([IO.File]::ReadAllLines($script:ConfigPath))), (New-Object Text.UTF8Encoding $false))
        }
        Move-Any "$to.part" $to
    } catch {
        $why = $_.Exception.Message
        try { Remove-Tree "$to.part" } catch { }
        throw (Say "The database could not be copied first, so nothing was upgraded. Is the disk full, or the database open in another program? ($why)" "Δεν έγινε πρώτα αντίγραφο της βάσης, οπότε δεν έγινε αναβάθμιση. Μήπως γέμισε ο δίσκος, ή η βάση είναι ανοιχτή σε άλλο πρόγραμμα; ($why)")
    }
    Log "The database and the settings, as they were, are in $to"
    # Never the one of now, which is not the last by name when the clock was ahead before.
    Get-ChildItem -LiteralPath $all -Directory -Filter "upgrade-*" | Where-Object { $_.Name -match '^upgrade-\d{8}-\d{6}$' -and $_.Name -ne (Split-Path $to -Leaf) } | Sort-Object Name -Descending | Select-Object -Skip ($KeepBackups - 1) |
        ForEach-Object { try { Remove-Tree $_.FullName } catch { Log "An old copy stays: $_" } }
}
function Copy-Any($from, $to) { [IO.File]::Copy($from, $to) }

# Only what the service itself makes, by name. Somebody may have put the media in here too.
function Remove-Data {
    $gone = @{
        "." = "config.toml", "config.toml.tmp", "media_assets.db", "media_assets.db-wal", "media_assets.db-shm", "media_assets.db-journal", "toolchain-hashes.json", "toolchain-hashes.json.tmp", "hardware-test.json", "hardware-test.tmp", "playout-transcode.lock"
        # The last of each: what SQLite had open beside it when the service was cut off.
        "backups" = "media_assets-*.db", ".media_assets-*.tmp", ".media_assets-*.tmp-*", "pre-migration-*.db", ".pre-migration-*.tmp", ".pre-migration-*.tmp-*"
        "logs" = "*.log", "*.????-??-??"
        "tls" = "identity.pem", "identity.tmp"
        "previews" = "*.thumb.jpg", "*.film.jpg", "*.wave.json", "*.tmp"
        "bin" = "ffmpeg.exe", "ffprobe.exe", "ffplay.exe", "*.exe.old", "ffmpeg-temp.zip"
    }
    $db = Join-Path $script:DataDir "media_assets.db"
    # Throws while anything has it open, and then nothing of it is deleted.
    if (Test-Any $db) { Wait-Try { [IO.File]::Open($db, "Open", "ReadWrite", "None").Dispose() } }
    Remove-One $script:ConfigPath
    # Half of a save that was cut off, with the token. The settings can be in another folder.
    Remove-One ([IO.Path]::ChangeExtension($script:ConfigPath, "toml.tmp"))
    # What the page of the settings has kept of it, with the token.
    $dir = Split-Path $script:ConfigPath
    if (Test-Any $dir) { Get-ChildItem -LiteralPath $dir -File -Force | Where-Object { $_.Name -match '^config\.\d{8}-\d{6}\.bak\.toml(\.tmp)?$' } | ForEach-Object { Remove-One $_.FullName } }
    Remove-Tree (Join-Path $script:DataDir "hardware-test.tmp.d")
    Get-Item -Path "$([WildcardPattern]::Escape((Join-Path $script:DataDir "bin")))\.staging-*" -Force -ErrorAction SilentlyContinue | ForEach-Object { Remove-Tree $_.FullName }
    $script:LogFile = ""
    foreach ($sub in $gone.Keys) {
        $dir = [IO.Path]::GetFullPath((Join-Path $script:DataDir $sub))
        if (-not (Test-Any $dir)) { continue }
        Get-ChildItem -LiteralPath $dir -File -Force | Where-Object { $f = $_.Name; $gone[$sub] | Where-Object { $f -like $_ } } | ForEach-Object { Remove-One $_.FullName }
        if ($sub -eq "backups") { Get-ChildItem -LiteralPath $dir -Directory | Where-Object { $_.Name -match '^upgrade-\d{8}-\d{6}(\.part)?$' } | ForEach-Object { Remove-Tree $_.FullName } }
        if ($sub -ne "." -and -not (Get-ChildItem -LiteralPath $dir -Force)) { Remove-Item -LiteralPath $dir }
    }
    if ((Test-Any $script:DataDir) -and -not (Get-ChildItem -LiteralPath $script:DataDir -Force)) { Remove-Item -LiteralPath $script:DataDir }
}

# ---- The actions ---------------------------------------------------------------------------------

function Assert-From($from) {
    if ($from -and -not (Test-Any (Join-Path $from $ExeName))) { Stop-With 20 (Say "There is no version in $from. Nothing was changed." "Δεν υπάρχει έκδοση στο $from. Δεν άλλαξε τίποτα.") }
}
# The install.ps1 of 1.0.0 looks at no -Action: whatever it is told, it stops the service, deletes it, and in
# Windows PowerShell cannot make it again. So the same command a second time would leave the PC without a
# service. In a folder with such a version this file takes that name, and the old one is kept beside it. In
# the folder of the version of now from the beginning, so that it is there however the upgrade ends.
function Add-WayBack($dir) {
    if (-not $dir -or -not (Test-Any (Join-Path $dir $ExeName))) { return }
    $file = Join-Path $dir "install.ps1"; $there = Test-Any $file
    if ($there -and [IO.File]::ReadAllText($file) -match 'ValidateSet\([^)]*"Previous"') { return }
    foreach ($f in $file, "$file.new") { if (Test-Any $f) { [IO.File]::SetAttributes($f, "Normal") } }
    [IO.File]::WriteAllBytes("$file.new", $Self)
    Move-Any "$file.new" $file $(if ($there) { "$file.before" })
}
function Install-It($from) {
    if ($Action -eq "Install") { Assert-Whole $from }
    if (-not $from -and -not (Test-Any (Join-Path $InstallDir $ExeName))) { Stop-With 20 "$ExeName is not in $InstallDir" }
    Assert-NoOther
    # First this, because it can take long, and then what is on air now.
    $answer = Get-MediaAnswer
    $script:Svc = Get-Svc       # it can have started or crashed meanwhile
    Assert-Quiet
    $before = $script:Svc
    $ran = $before -and $before.State -ne "Stopped"
    # Or an upgrade that was cut short has left it down.
    $crashed = $before -and -not $ran -and ($before.Crashed -or (Test-Any (& $Note)))
    New-Item -ItemType Directory -Force (Join-Path $script:DataDir "logs") | Out-Null
    $script:LogFile = Join-Path $script:DataDir "logs\installer.log"
    Log "$Action in $InstallDir, data in $script:DataDir"

    if (-not (Test-Any (& $Note))) {
        Clear-Old
        if (Test-Any (& $OldDir)) { Stop-With 20 (Say "$(& $OldDir) could not be put away. Is something in it or in `"previous`" open? Nothing was changed." "Το $(& $OldDir) δεν μπόρεσε να μετακινηθεί. Μήπως κάτι μέσα του ή μέσα στο `"previous`" είναι ανοιχτό; Δεν άλλαξε τίποτα.") }
        Assert-From $from
        Assert-RoomForCopy
        Add-WayBack $InstallDir
        Add-WayBack $from
    }

    if ($ran) {
        Log "Stopping the service"
        if (-not (Stop-AndWait)) {
            $again = Resume-AfterStop
            $and = if ($again) { Say "And now $again. Restart the PC when it can be done." "Τώρα δεν απαντά ($again). Κάνε επανεκκίνηση του PC όταν γίνεται." } else { Say "It is running." "Τρέχει κανονικά." }
            Stop-With $(if ($again) { 22 } else { 20 }) (Say "The service did not stop in $StopLimit seconds, so nothing was changed. $and" "Η υπηρεσία δεν σταμάτησε σε $StopLimit δευτερόλεπτα, οπότε δεν άλλαξε τίποτα. $and")
        }
    }
    $made = $false; $moved = $false
    try {
        if (Test-Any (& $Note)) {
            Log "An earlier upgrade was cut short: its files go back first"
            Undo-Place
            Undo-Switch
            Add-WayBack $InstallDir
            # That was the way back already, if there is none before it.
            if ($Action -eq "Previous" -and -not $script:Kept -and -not (Test-Any (Join-Path $from $ExeName)) -and (Test-Any (Join-Path $InstallDir $ExeName))) { $from = "" }
            Assert-From $from
            Add-WayBack $from
        }
        # Also without a service: data of an earlier installation is taken over just the same.
        # Windows may just have started one that had crashed. If it does that during the copy, the copy is
        # refused, because the files are not the same or are open.
        if ($crashed -and -not (Stop-AndWait)) { throw "the service does not stop" }
        Backup-Data
        if ($from) { Log "Changing the files"; $moved = $true; Switch-Files $from }
        $path = Get-ServicePath
        if (-not $before) { Grant-DataDir; New-Svc $path; $made = $true }
        elseif ($before.Path -ne $path) { Log "The service starts from $InstallDir now"; Set-SvcPath $path }
        $later = -not (Test-Any $script:ConfigPath)
        Close-Settings $answer
        if ($ran -or $crashed -or -not $before) {
            # Windows itself starts one that has crashed, and that could have been in the middle.
            if ($crashed -and -not (Stop-AndWait)) { throw "the service does not stop" }
            Log "Starting the service"
            $why = Start-AndWait
            if ($why) { throw "The new version did not start: $why" }
            if ($later) { Close-Settings }      # the service has just made them
        } else { Log "The service was stopped before, and stays stopped" }
        if ($moved) { Complete-Switch }
    } catch {
        $what = $_.Exception.Message
        Log "Not done: $what"
        try {
            if (-not (Stop-AndWait)) { throw "the service does not stop" }
            if ($made) { Remove-Svc }
            elseif ($before -and (Get-Svc).Path -ne $before.Path) { Set-SvcPath $before.Path }
            try { if ($moved) { Undo-Switch } }
            finally {
                # Also with files that did not go back: what there is may work.
                if ($crashed) { Send-SvcStart }
                $why = if ($ran) { Start-AndWait }
            }
            if ($why) { throw $why }
        } catch {
            Log "And the version before is not back: $_"
            # Both can have the same reason, such as a wrong line in the settings.
            $second = if ($what.Contains("$_")) { Say "for the same reason" "για τον ίδιο λόγο" } else { Limit-Text "$_" 150 }
            Stop-With 22 (Say "$what`r`n`r`nThe version before did not come back either: $second`r`nRun this again, or see $script:LogFile" "$what`r`n`r`nΔεν γύρισε ούτε η προηγούμενη έκδοση: $second`r`nΤρέξε το ξανά, ή δες το $script:LogFile")
        }
        Log "The version before is back"
        $now = if ($script:Back) { Say "The service starts from $script:Back again, as before the upgrade that was cut short." "Η υπηρεσία ξεκινά πάλι από το $script:Back, όπως πριν από την αναβάθμιση που κόπηκε." } else { Say "Everything is as it was before." "Όλα είναι όπως ήταν πριν." }
        Stop-With 21 "$what`r`n`r`n$now"
    }
    # From here on the new version is in place and works, whatever happens to a shortcut.
    try { Set-Links (-not $before) } catch { Log "No shortcut: $_" }
    try { Add-EventSource } catch { Log "No source in the Event Log: $_" }
    $done = if (-not $ran -and -not $crashed -and $before) { Say "Done. The service was stopped, and stays stopped." "Έγινε. Η υπηρεσία ήταν σταματημένη, και μένει σταματημένη." } else { Say "Done. PlayoutTranscode is at $(Get-Url)" "Έγινε. Το PlayoutTranscode είναι στο $(Get-Url)" }
    if (-not $before) {
        $done += "`r`n`r`n" + (Say "The account of the service, $Account, needs the right to change the media folders:" "Ο λογαριασμός της υπηρεσίας, $Account, θέλει δικαίωμα αλλαγής στους φακέλους των media:") +
            "`r`nicacls `"<folder>`" /grant `"${Account}:(OI)(CI)M`" /T"
    }
    $done
}

# The password of the mail server and the webhook are in the Credential Manager of the account of the service,
# and only that account can delete them. So the service, which has stopped, is started once with a word for
# that, and then it is deleted. A version without that word would start as usual: the answer that is waited for
# is in the exe of one that knows it. Returns whether they are gone. Nothing in here stops the removal.
function Clear-Secrets {
    try {
        $done = "forget-secrets: done"
        if (-not $script:Svc) { return $false }
        if ($script:Svc.Path -notmatch '\sservice-run(\s|$)' -or -not [Text.Encoding]::GetEncoding(28591).GetString([IO.File]::ReadAllBytes((Get-Program $script:Svc.Path))).Contains($done)) {
            Log "This version cannot delete its secrets"; return $false
        }
        $began = (Get-Date).AddSeconds(-1); $until = (Get-Date).AddSeconds($ForgetLimit)
        $sc = Send-SvcForget; $answer = ""; $down = 0
        while (-not $answer -and (Get-Date) -lt $until) {
            Start-Sleep -Milliseconds 300
            $refused = $sc.HasExited -and $sc.ExitCode -ne 0
            # Gone without a word: not waited for until Windows starts it again, as after a crash, in 5 s.
            if ($sc.HasExited -and (Get-Svc).State -eq "Stopped") { $down++ }
            $answer = Get-ForgetAnswer $began
            if ($answer) { break }
            if ($refused) { $answer = "Windows did not start the service ($($sc.ExitCode))" } elseif ($down -ge 4) { $answer = "The service ended without an answer" }
        }
        Log $(if ($answer) { $answer } else { "The service did not answer in $ForgetLimit seconds" })
        # It ends by itself. If not, it is in the way, and the service is deleted next.
        while (($id = (Get-Svc).ProcessId) -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 300 }
        if ($id) { Stop-Process -Id $id -Force }
        $answer -eq $done
    } catch { Log "The secrets: $_"; $false }
}
function Uninstall-It {
    # Of another folder, if there are two: that one stays, and the data that it works with.
    $other = ""
    if ($script:Svc -and $script:Svc.Path.TrimStart('"', " ") -notlike "$([WildcardPattern]::Escape($InstallDir))\*") { $other = $script:Svc.Path; $script:Svc = $null }
    if ($Purge -and -not $other -and [IO.Path]::GetPathRoot($script:DataDir).TrimEnd("\") -eq [IO.Path]::GetFullPath($script:DataDir).TrimEnd("\")) {
        Stop-With 20 (Say "The settings and the database are in $script:DataDir, among everything else of that disk. Remove without them, and delete them by hand. Nothing was changed." "Οι ρυθμίσεις και η βάση είναι στο $script:DataDir, μαζί με όλα τα άλλα του δίσκου. Κάνε αφαίρεση χωρίς αυτά, και σβήσε τα με το χέρι. Δεν άλλαξε τίποτα.")
    }
    Assert-NoOther
    if ($script:Svc) {
        Assert-Quiet
        if ((Test-Any (Join-Path $script:DataDir "logs"))) { $script:LogFile = Join-Path $script:DataDir "logs\installer.log" }
        Log "Removing the service"
        if (-not (Stop-AndWait)) { Stop-With 20 (Say "The service did not stop in $StopLimit seconds, so nothing was removed." "Η υπηρεσία δεν σταμάτησε σε $StopLimit δευτερόλεπτα, οπότε δεν αφαιρέθηκε τίποτα.") }
        $script:Changed = $true
        if ($Purge) { $forgotten = Clear-Secrets }
        Remove-Svc
        try { Remove-EventSource } catch { Log "The source in the Event Log stays: $_" }
        foreach ($dir in Get-LinkFolders) { $f = Join-Path $dir "PlayoutTranscode.url"; if (Test-Any $f) { Remove-Item -LiteralPath $f } }
    }
    # Only what this program has put there. The folder can hold other things, and its own data too.
    $names = @("SHA256SUMS.txt", "install.ps1", "install.ps1.before", "install.ps1.new", $ExeName)
    $sums = Join-Path $InstallDir "SHA256SUMS.txt"
    if (Test-Any $sums) { $names += [IO.File]::ReadAllLines($sums) | Where-Object { $_ -match '^[0-9a-f]{64}  [^.\\/]' -and $_ -notmatch '\.\.|:' } | ForEach-Object { $_.Substring(66) } }   # it may be damaged
    $dirs = New-Object System.Collections.Generic.HashSet[string]
    $script:Changed = $true
    foreach ($name in $names) {
        Remove-One (Join-Path $InstallDir $name)
        for ($d = Split-Path $name; $d; $d = Split-Path $d) { [void]$dirs.Add($d) }
    }
    foreach ($d in $dirs | Sort-Object Length -Descending) {
        $d = Join-Path $InstallDir $d
        if ((Test-Any $d) -and -not (Get-ChildItem -LiteralPath $d -Force)) { Remove-Item -LiteralPath $d }
    }
    foreach ($d in ".old", ".new", "previous") { Remove-Tree (Join-Path $InstallDir $d) }
    Log "Removed"
    if ($other) { return (Say "The program in $InstallDir was removed. The service runs from another folder and stays, with its settings and its database: $other" "Το πρόγραμμα στο $InstallDir αφαιρέθηκε. Η υπηρεσία τρέχει από άλλο φάκελο και μένει, με τις ρυθμίσεις και τη βάση της: $other") }
    if ($Purge) {
        $left = if (-not $forgotten) { Say "`r`n`r`nIf notifications were set up, the password of the mail server and the address and secret of the webhook may still be in the Windows Credential Manager, in the account of the service." "`r`n`r`nΑν είχαν οριστεί ειδοποιήσεις, ο κωδικός του email και η διεύθυνση και το μυστικό του webhook μπορεί να έμειναν στο Credential Manager των Windows, στον λογαριασμό της υπηρεσίας." }
        try { Remove-Data } catch {
            Stop-With 22 (Say "PlayoutTranscode was removed, but not all of its data. Delete the rest by hand: $script:DataDir and $script:ConfigPath ($_)$left" "Το PlayoutTranscode αφαιρέθηκε, αλλά όχι όλα τα δεδομένα του. Σβήσε τα υπόλοιπα με το χέρι: $script:DataDir και $script:ConfigPath ($_)$left")
        }
        return (Say "PlayoutTranscode was removed, with its settings and its database. The media and their sidecars are where they were.$left" "Το PlayoutTranscode αφαιρέθηκε, μαζί με τις ρυθμίσεις και τη βάση του. Τα media και τα sidecars τους είναι εκεί που ήταν.$left")
    }
    Say "PlayoutTranscode was removed. The settings and the database are still in $script:DataDir, and the media where they were." "Το PlayoutTranscode αφαιρέθηκε. Οι ρυθμίσεις και η βάση είναι ακόμη στο $script:DataDir, και τα media εκεί που ήταν."
}

# Returns the exit code. The last message is in $script:Text.
function Invoke-Action {
    $code = 0; $script:LogFile = ""; $script:Changed = $false; $script:Back = ""; $script:Kept = $false
    $one = New-Object Threading.Mutex $false, $OnlyOne
    try {
        $script:InstallDir = [IO.Path]::GetFullPath($InstallDir).TrimEnd("\")
        $mine = try { $one.WaitOne(0) } catch [Threading.AbandonedMutexException] { $true }
        if (-not $mine) { Stop-With 20 (Say "Another installation is running." "Τρέχει ήδη μια εγκατάσταση.") }
        Read-Places
        $said = switch ($Action) {
            "Check" { Assert-Room; Assert-NoOther; Assert-Quiet }
            "Register" { Install-It "" }
            "Install" { if (-not $From) { throw "-From is missing" }; Install-It ([IO.Path]::GetFullPath($From).TrimEnd("\")) }
            "Previous" { Install-It (Join-Path $InstallDir "previous") }
            "Uninstall" { Uninstall-It }
        }
    } catch {
        $code = $_.Exception.Data["code"]; $said = $_.Exception.Message
        if (-not $code) { $code = if ($script:Changed) { 22 } else { 20 }; Log ($_ | Out-String) }
    } finally { if ($mine) { $one.ReleaseMutex() }; $one.Dispose() }
    $script:Text = @($said) -join "`r`n"
    $code
}

if ($Action -eq "None") { return }
$code = Invoke-Action
if ($Text) { Write-Host $Text }
if ($Report) { [IO.File]::WriteAllText($Report, $Text, [Text.Encoding]::Unicode) }
exit $code
