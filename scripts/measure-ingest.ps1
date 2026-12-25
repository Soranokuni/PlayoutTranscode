# Measures what one ingest costs: time and CPU per pipeline stage, how many
# ffmpeg / ffprobe processes ran, how much the service itself read (hashing),
# and what the service costs while it does nothing.
#
# It runs the given build in a new, empty folder on its own port and feeds it
# the files of -MediaDir one at a time. The build is not modified: ffmpeg and
# ffprobe are replaced through [toolchain_policy] by a stand-in that times the
# real tools (measure-tool-shim.rs). Run it on two builds with the same media
# and compare the two results.json files.
#
#   pwsh scripts/measure-ingest.ps1 -Exe C:\deploy\PlayoutTranscode.exe `
#        -FfmpegDir C:\deploy\Requirements\ffmpeg\bin `
#        -MediaDir C:\bench-media -OutDir D:\bench\run1
#
# Installs nothing and needs no elevation. The numbers are only comparable on
# the same machine, with nothing else running.
#
# The "(service)" rows are the time in which no tool ran. They hold the hashing,
# and also what surrounds it: queries, QC, rename, sidecar, the up to 100 ms
# child.rs takes to notice that a tool ended, 200 ms of flush wait after an
# encode. The source was just copied, so it is probably hashed from the disk cache.
# A build that hashes while a tool runs shows less there without doing less
# work: compare "Outside encode s" and the CPU columns for that.
param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$FfmpegDir,
    [Parameter(Mandatory)][string]$MediaDir,
    # Must not exist yet. Keep it outside target\, and on the disk to be measured.
    [Parameter(Mandatory)][string]$OutDir,
    [int]$Port = 4373,
    [int]$IdleSeconds = 60,
    [int]$TimeoutMinutes = 60,
    [string]$Label = "",
    # Keep the encoded files. Without it only the numbers and the logs stay.
    [switch]$KeepMedia
)

$ErrorActionPreference = "Stop"
$inv = [Globalization.CultureInfo]::InvariantCulture

foreach ($p in $Exe, (Join-Path $FfmpegDir "ffmpeg.exe"), (Join-Path $FfmpegDir "ffprobe.exe")) {
    if (-not (Test-Path -LiteralPath $p -PathType Leaf)) { throw "Not found: $p" }
}
if (Test-Path -LiteralPath $OutDir) { throw "$OutDir already exists; give a new folder" }
$media = @(Get-ChildItem -LiteralPath $MediaDir -File | Where-Object Extension -In ".mp4", ".mkv", ".mxf", ".mov", ".mpg", ".ts" | Sort-Object Name)
if (-not $media) { throw "No media in $MediaDir" }
if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) { throw "Port $Port is in use" }

$OutDir = (New-Item -ItemType Directory -Path $OutDir).FullName
$tools, $data, $watch, $target, $staging = "tools", "data", "watch", "target", "staging" |
    ForEach-Object { (New-Item -ItemType Directory -Path (Join-Path $OutDir $_)).FullName }
$shimLog = Join-Path $OutDir "tools.jsonl"

& rustc -O --edition 2021 -o (Join-Path $tools "ffmpeg.exe") (Join-Path $PSScriptRoot "measure-tool-shim.rs")
if ($LASTEXITCODE -ne 0) { throw "rustc failed" }
Copy-Item (Join-Path $tools "ffmpeg.exe") (Join-Path $tools "ffprobe.exe")

function Toml([string]$p) { $p -replace '\\', '/' }
[IO.File]::WriteAllText((Join-Path $data "config.toml"), @"
initialized = true

[server]
web_port = $Port
bind_address = "127.0.0.1"

[paths]
watch_folder = "$(Toml $watch)"
target_folder = "$(Toml $target)"

[toolchain_policy]
ffmpeg_path = "$(Toml (Join-Path $tools "ffmpeg.exe"))"
ffprobe_path = "$(Toml (Join-Path $tools "ffprobe.exe"))"
"@)

function Get-Counters([int]$Id) {
    $p = Get-Process -Id $Id
    [pscustomobject]@{
        cpu_s      = $p.TotalProcessorTime.TotalSeconds
        ws_mb      = [math]::Round($p.WorkingSet64 / 1MB, 1)
        private_mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 1)
        peak_ws_mb = [math]::Round($p.PeakWorkingSet64 / 1MB, 1)
        read_mb    = [math]::Round((Get-CimInstance Win32_Process -Filter "ProcessId=$Id").ReadTransferCount / 1MB, 1)
    }
}

function Read-Shared([string]$Path) {
    # The service and the shim keep these files open for writing.
    if (-not (Test-Path -LiteralPath $Path)) { return @() }
    $fs = [IO.File]::Open($Path, "Open", "Read", "ReadWrite")
    try { (New-Object IO.StreamReader($fs, [Text.Encoding]::UTF8)).ReadToEnd() -split "`n" | Where-Object { $_ } }
    finally { $fs.Dispose() }
}

# The time of the last service log line that starts with $Prefix and names $Path.
function Get-LogTimeMs([string]$Prefix, [string]$Path) {
    $hit = $null
    foreach ($f in Get-ChildItem (Join-Path $data "logs") -Filter "transcode.log*" -ErrorAction SilentlyContinue) {
        foreach ($line in Read-Shared $f.FullName) {
            if (-not $line.Contains($Prefix)) { continue }
            $e = $line | ConvertFrom-Json
            if ($e.fields.message.StartsWith($Prefix) -and $e.fields.message.Contains($Path)) {
                # ConvertFrom-Json turns the stamp into a DateTime in pwsh 7.
                $ts = if ($e.timestamp -is [datetime]) { $e.timestamp } else { [datetime]::Parse($e.timestamp, $inv) }
                $hit = ([DateTimeOffset]$ts.ToUniversalTime()).ToUnixTimeMilliseconds()
            }
        }
    }
    $hit
}

function Get-Stage($Call, [string]$Source) {
    $a = $Call.args
    # Since 4.0.0: thumbnail, filmstrip and waveform, made after the file is ready.
    if ($a -contains "pipe:1" -and $a -notcontains "-progress") { return "previews (after ready)" }
    $onSource = $a -contains $Source
    if ($Call.tool -eq "ffprobe") {
        if ($a -contains "-show_entries") { return "keyframes" }
        if ($a -contains "-select_streams") { return "probe audio tracks" }
        if ($onSource) { return "probe source" }
        return "probe output"
    }
    if ($a -contains "idet") { return "scan detection" }
    if ($a -contains "-filters" -or $a -contains "-buildconf") { return "tool capabilities" }
    if ("$a" -match "loudnorm.*print_format=json" -and $a -contains "null") {
        if ($onSource) { return "loudness source" }
        return "loudness output"
    }
    "encode"
}

$env:PT_SHIM_REAL_DIR = (Resolve-Path -LiteralPath $FfmpegDir).Path
$env:PT_SHIM_LOG = $shimLog
$base = "http://127.0.0.1:$Port"
$svc = $null
try {
    $started = Get-Date
    $svc = Start-Process -FilePath $Exe -ArgumentList "--data-dir", "`"$data`"", "run" -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput (Join-Path $OutDir "service.out") -RedirectStandardError (Join-Path $OutDir "service.err")
    $health = $null
    while (-not $health) {
        if ($svc.HasExited) { throw "The service exited at start; see $OutDir\service.err" }
        if (((Get-Date) - $started).TotalSeconds -gt 60) { throw "No answer on $base after 60 s" }
        try { $health = Invoke-RestMethod "$base/api/health" -TimeoutSec 2 } catch { Start-Sleep -Milliseconds 100 }
    }
    $startupMs = [int]((Get-Date) - $started).TotalMilliseconds
    Write-Host "Service $($health.version) up in $startupMs ms"

    $idle = $null
    if ($IdleSeconds -gt 0) {
        Start-Sleep -Seconds 15
        $a = Get-Counters $svc.Id
        $sw = [Diagnostics.Stopwatch]::StartNew()
        Start-Sleep -Seconds $IdleSeconds
        $b = Get-Counters $svc.Id
        $idle = [ordered]@{
            seconds       = [math]::Round($sw.Elapsed.TotalSeconds, 1)
            cpu_ms        = [math]::Round(($b.cpu_s - $a.cpu_s) * 1000)
            one_core_pct  = [math]::Round(100 * ($b.cpu_s - $a.cpu_s) / $sw.Elapsed.TotalSeconds, 3)
            working_set_mb = $b.ws_mb
            private_mb    = $b.private_mb
        }
        Write-Host "Idle: $($idle.one_core_pct)% of one core, $($idle.working_set_mb) MB"
    }

    $aborted = $null
    $results = foreach ($f in $media) {
        Write-Host "Ingest $($f.Name) ..." -NoNewline
        $staged = Join-Path $staging $f.Name
        # Spelled the way the service builds it: config path, then the name.
        $source = "$(Toml $watch)\$($f.Name)"
        Copy-Item -LiteralPath $f.FullName -Destination $staged
        $before = Get-Counters $svc.Id
        # A rename, so the watcher sees a complete file at a known moment.
        $dropMs = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        Move-Item -LiteralPath $staged -Destination $source

        $job = $null
        $deadline = (Get-Date).AddMinutes($TimeoutMinutes)
        while (-not $job) {
            # The files already measured are still reported.
            if ((Get-Date) -gt $deadline) { $aborted = "$($f.Name) did not finish in $TimeoutMinutes minutes"; break }
            if ($svc.HasExited) { $aborted = "The service exited during $($f.Name)"; break }
            Start-Sleep -Milliseconds 500
            $job = @(Invoke-RestMethod "$base/api/jobs") | ForEach-Object { $_ } |
                Where-Object { $_.input_path -eq $source -and $_.phase -in "completed", "failed", "skipped" } | Select-Object -First 1
        }
        if ($aborted) { Write-Host " $aborted"; break }
        Start-Sleep -Milliseconds 500 # the last log line and the shim line
        $after = Get-Counters $svc.Id
        # Not part of the time to ready, but they read the file that is deleted below.
        for ($i = 0; $i -lt 240; $i++) {
            $made = $null
            try { $made = (Invoke-RestMethod "$base/api/config").performance.previews_active } catch { }
            $asset = if ($job.uuid) { try { Invoke-RestMethod "$base/api/v2/assets/$($job.uuid)" } catch { $null } }
            if (-not $made -or $asset.analysis.filmstrip -or $job.phase -ne "completed") { break }
            Start-Sleep -Milliseconds 500
        }
        Start-Sleep -Milliseconds 200

        $all = @(Read-Shared $shimLog | ForEach-Object { $_ | ConvertFrom-Json } | Where-Object { $_.start_ms -ge $dropMs -and $_.args -notcontains "-version" } | Sort-Object start_ms)
        $previews = @($all | Where-Object { (Get-Stage $_ $source) -eq "previews (after ready)" })
        $calls = @($all | Where-Object { (Get-Stage $_ $source) -ne "previews (after ready)" })
        $readyMs = Get-LogTimeMs "Watch: stable file ready" $source
        # Since 4.0.0 a file that is seen to be whole does not wait for the polls.
        if (-not $readyMs) { $readyMs = Get-LogTimeMs "Watch: complete file ready" $source }
        $doneMs = Get-LogTimeMs "Completed and verified" $source
        $stages = [Collections.Generic.List[object]]::new()
        $add = { param($n, $wall, $cpu, $count) $stages.Add([pscustomobject]@{ stage = $n; wall_s = [math]::Round($wall / 1000, 2); cpu_s = [math]::Round($cpu / 1000, 2); processes = $count }) }

        if ($readyMs) { & $add "wait for a stable file" ($readyMs - $dropMs) 0 0 }
        if ($calls) {
            if ($readyMs) { & $add "hash source (service)" ($calls[0].start_ms - $readyMs) 0 0 }
            foreach ($g in $calls | Group-Object { Get-Stage $_ $source }) {
                $wall = ($g.Group | ForEach-Object { $_.end_ms - $_.start_ms } | Measure-Object -Sum).Sum
                & $add $g.Name $wall ($g.Group | Measure-Object cpu_ms -Sum).Sum $g.Count
            }
            # Tools may overlap, so a gap starts at the latest end so far.
            $gaps = 0
            $lastEnd = $calls[0].end_ms
            foreach ($c in $calls) {
                $gaps += [math]::Max(0, $c.start_ms - $lastEnd)
                $lastEnd = [math]::Max($lastEnd, $c.end_ms)
            }
            & $add "between processes (service)" $gaps 0 0
            if ($doneMs) { & $add "hash output and publish (service)" ($doneMs - $lastEnd) 0 0 }
        }
        if ($previews) {
            & $add "previews (after ready)" ($previews | ForEach-Object { $_.end_ms - $_.start_ms } | Measure-Object -Sum).Sum ($previews | Measure-Object cpu_ms -Sum).Sum $previews.Count
        }

        $outMb = 0
        if ($job.output_path -and (Test-Path -LiteralPath $job.output_path)) {
            $outMb = [math]::Round((Get-Item -LiteralPath $job.output_path).Length / 1MB, 1)
            if (-not $KeepMedia) { Remove-Item -LiteralPath $job.output_path }
        }
        if (-not $KeepMedia) { Remove-Item -LiteralPath $source -ErrorAction SilentlyContinue }

        $endMs = if ($doneMs) { $doneMs } else { [DateTimeOffset]::Parse($job.finished_at, $inv).ToUnixTimeMilliseconds() }
        $encodeMs = ($calls | Where-Object { (Get-Stage $_ $source) -eq "encode" } | ForEach-Object { $_.end_ms - $_.start_ms } | Measure-Object -Sum).Sum
        # `completed` also covers a failed QC: only the asset says so.
        $toolCpu = ($calls | Measure-Object cpu_ms -Sum).Sum / 1000
        $workS = ($endMs - $(if ($readyMs) { $readyMs } else { $dropMs })) / 1000
        Write-Host " $($job.phase), asset $($asset.status), profile $($job.profile), $([math]::Round($workS, 1)) s"
        [pscustomobject]@{
            file = $f.Name; phase = $job.phase; error = $job.error; asset_status = $asset.status; warnings = @($asset.warnings)
            outside_encode_s = [math]::Round($workS - $encodeMs / 1000, 1); profile = $job.profile
            duration_s = [math]::Round($job.duration_secs, 1)
            source_mb = [math]::Round($f.Length / 1MB, 1); output_mb = $outMb
            total_s = [math]::Round(($endMs - $dropMs) / 1000, 1); work_s = [math]::Round($workS, 1)
            x_realtime = if ($workS -gt 0) { [math]::Round($job.duration_secs / $workS, 2) } else { 0 }
            ffmpeg_calls = @($calls | Where-Object tool -EQ "ffmpeg").Count
            ffprobe_calls = @($calls | Where-Object tool -EQ "ffprobe").Count
            tools_cpu_s = [math]::Round($toolCpu, 1)
            service_cpu_s = [math]::Round($after.cpu_s - $before.cpu_s, 1)
            service_read_mb = [math]::Round($after.read_mb - $before.read_mb, 1)
            avg_cores = if ($workS -gt 0) { [math]::Round(($toolCpu + $after.cpu_s - $before.cpu_s) / $workS, 1) } else { 0 }
            ffmpeg_peak_mb = ($calls | Measure-Object peak_mb -Maximum).Maximum
            service_peak_mb = $after.peak_ws_mb
            stages = $stages
        }
    }
} finally {
    if ($svc -and -not $svc.HasExited) { Stop-Process -Id $svc.Id -Force }
    Remove-Item Env:PT_SHIM_REAL_DIR, Env:PT_SHIM_LOG -ErrorAction SilentlyContinue
}

$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1
$report = [ordered]@{
    label = $Label; measured_at = (Get-Date).ToString("s"); service_version = $health.version
    exe_sha256 = (Get-FileHash -LiteralPath $Exe).Hash.ToLower()
    ffmpeg_sha256 = (Get-FileHash -LiteralPath (Join-Path $FfmpegDir "ffmpeg.exe")).Hash.ToLower()
    machine = [ordered]@{ cpu = $cpu.Name.Trim(); cores = $cpu.NumberOfLogicalProcessors; ram_gb = [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB) }
    aborted = $aborted; startup_ms = $startupMs; idle = $idle; files = @($results)
}
$report | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $OutDir "results.json") -Encoding UTF8

# results.md: one summary row per file, then seconds per stage.
$n = { param($v) ([double]$v).ToString("0.##", $inv) }
$md = @("# Ingest cost: $Label", "",
    "$($report.machine.cpu), $($report.machine.cores) cores, $($report.machine.ram_gb) GB. Service $($health.version), up in $startupMs ms.")
if ($idle) { $md += "Idle for $($idle.seconds) s: $(& $n $idle.one_core_pct)% of one core, $(& $n $idle.working_set_mb) MB working set, $(& $n $idle.private_mb) MB private." }
$md += "", "| File | Profile | Result | Length s | Source MB | Output MB | Work s | Outside encode s | x realtime | ffmpeg / ffprobe | Tools CPU s | Service CPU s | Service read MB | Avg cores | ffmpeg peak MB |",
    "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|"
foreach ($r in $results) {
    $md += "| $($r.file) | $($r.profile) | $(if ($r.asset_status) { $r.asset_status } else { $r.phase }) | $(& $n $r.duration_s) | $(& $n $r.source_mb) | $(& $n $r.output_mb) | $(& $n $r.work_s) | $(& $n $r.outside_encode_s) | $(& $n $r.x_realtime) | $($r.ffmpeg_calls) / $($r.ffprobe_calls) | $(& $n $r.tools_cpu_s) | $(& $n $r.service_cpu_s) | $(& $n $r.service_read_mb) | $(& $n $r.avg_cores) | $($r.ffmpeg_peak_mb) |"
}
$order = "wait for a stable file", "hash source (service)", "probe source", "scan detection", "tool capabilities", "probe audio tracks", "loudness source",
    "encode", "probe output", "loudness output", "keyframes", "between processes (service)", "hash output and publish (service)", "previews (after ready)"
if ($aborted) { $md += "", "**Stopped early:** $aborted" }
$md += "", "Seconds per stage, with CPU seconds in brackets where a child process did the work. The (service) rows are the time no tool ran: hashing, and the queries, QC, renames and polling around it.", "",
    ("| Stage | " + (($results | ForEach-Object file) -join " | ") + " |"), ("|---|" + ("---|" * @($results).Count))
foreach ($s in $order) {
    $cells = foreach ($r in $results) {
        $hit = $r.stages | Where-Object stage -EQ $s
        if (-not $hit) { "" } elseif ($hit.processes) { "$(& $n $hit.wall_s) ($(& $n $hit.cpu_s))" } else { & $n $hit.wall_s }
    }
    $md += "| $s | " + ($cells -join " | ") + " |"
}
$md | Set-Content (Join-Path $OutDir "results.md") -Encoding UTF8
if (-not $KeepMedia) { Remove-Item -LiteralPath $staging -Recurse }
Write-Host "Results: $OutDir\results.md"
