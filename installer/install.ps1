# Registers the service after its files are in place. Run as administrator, from the folder of the program.
#
# T2-1: the service is registered against `service-run`, the Service Control
# Manager entry point, not `run`. `run` is a plain console program: the SCM
# waits for a status report that never arrives and fails the start with
# error 1053 after 30 s, which is why "Install as Windows Service" never
# produced a working service (F-11).
#
# It runs as NT AUTHORITY\LocalService, not LocalSystem: the service needs
# filesystem access to the media folders and nothing else, and LocalSystem
# hands a compromised FFmpeg invocation the whole machine.
#
# Because LocalService cannot write under Program Files, all mutable state
# lives in %ProgramData%\PlayoutTranscode (T2-2), created and ACL'd here.
$ErrorActionPreference = "Stop"
Write-Host "=== PlayoutTranscode Post-Install ===" -ForegroundColor Cyan

$exeDir  = $PSScriptRoot
$exePath = Join-Path $exeDir "PlayoutTranscode.exe"
if (-not (Test-Path -LiteralPath $exePath)) {
    Write-Error "PlayoutTranscode.exe not found at $exePath"
    exit 1
}

$svcName    = "PlayoutTranscode"
$svcAccount = "NT AUTHORITY\LocalService"
$dataDir    = Join-Path $env:ProgramData "PlayoutTranscode"
$logDir     = Join-Path $dataDir "logs"
$configPath = Join-Path $dataDir "config.toml"

New-Item -ItemType Directory -Path $dataDir -Force | Out-Null
New-Item -ItemType Directory -Path $logDir  -Force | Out-Null

if (-not (Test-Path -LiteralPath $configPath)) {
    $example = Join-Path $exeDir "config.toml.example"
    if (Test-Path -LiteralPath $example) {
        Copy-Item -LiteralPath $example -Destination $configPath
        Write-Host "Created default config at $configPath" -ForegroundColor Green
        Write-Host "Edit it to set the watch and target folders." -ForegroundColor Yellow
    }
}

# The service account needs Modify on the data directory: config.toml, the
# asset registry, the rotated logs and any downloaded toolchain all live there.
Write-Host "Granting $svcAccount Modify on $dataDir" -ForegroundColor Yellow
& icacls.exe $dataDir /grant "${svcAccount}:(OI)(CI)M" /T /C | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "icacls returned $LASTEXITCODE. The service may not be able to write to $dataDir."
}

# Re-registering is the supported upgrade path; sc.exe cannot edit obj= and
# binPath= atomically, and a stale binPath is how a half-upgraded install
# keeps launching the old entry point.
$existing = Get-Service -Name $svcName -ErrorAction SilentlyContinue
if ($existing) {
    Write-Host "Service $svcName exists; stopping and removing it..." -ForegroundColor Yellow
    Stop-Service -Name $svcName -Force -ErrorAction SilentlyContinue
    & sc.exe delete $svcName | Out-Null
    # sc.exe delete is asynchronous; wait for the name to be released.
    for ($i = 0; $i -lt 30; $i++) {
        if (-not (Get-Service -Name $svcName -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 500
    }
}

$binPath = '"{0}" service-run --data-dir "{1}" --config "{2}"' -f $exePath, $dataDir, $configPath
& sc.exe create $svcName binPath= $binPath start= auto obj= $svcAccount DisplayName= "PlayoutTranscode Media Service" | Out-Null
if ($LASTEXITCODE -ne 0) { Write-Error "sc.exe create failed with $LASTEXITCODE"; exit 1 }

& sc.exe description $svcName "Automated broadcast media transcoding service" | Out-Null

# Restart after a crash: 5 s, then 30 s, then every 60 s; the failure count
# resets daily so a long-lived service is not permanently in "failed" state.
& sc.exe failure $svcName reset= 86400 actions= restart/5000/restart/30000/restart/60000 | Out-Null

& sc.exe start $svcName | Out-Null
if ($LASTEXITCODE -ne 0) {
    Write-Warning "sc.exe start returned $LASTEXITCODE. Check $logDir and 'sc query $svcName'."
}

# Desktop shortcut
$desktop      = [Environment]::GetFolderPath("CommonDesktopDirectory")
$shortcutPath = Join-Path $desktop "PlayoutTranscode.url"
$webUrl       = "http://127.0.0.1:4353"
"[InternetShortcut]`r`nURL=$webUrl" | Out-File -FilePath $shortcutPath -Encoding ASCII

# Start Menu folder
$startMenu = Join-Path ([Environment]::GetFolderPath("CommonPrograms")) "PlayoutTranscode"
New-Item -ItemType Directory -Path $startMenu -Force | Out-Null
Copy-Item -LiteralPath $shortcutPath -Destination (Join-Path $startMenu "PlayoutTranscode Web UI.url") -Force

Write-Host ""
Write-Host "Installation complete." -ForegroundColor Green
Write-Host "  Service account : $svcAccount"
Write-Host "  Data directory  : $dataDir"
Write-Host "  Config          : $configPath"
Write-Host "  Web UI          : $webUrl"
Write-Host ""
Write-Host "Grant $svcAccount Modify on the watch and target folders before starting ingest:" -ForegroundColor Yellow
Write-Host "  icacls ""<watch folder>"" /grant ""$svcAccount`:(OI)(CI)M"" /T" -ForegroundColor Yellow
Write-Host "  icacls ""<target folder>"" /grant ""$svcAccount`:(OI)(CI)M"" /T" -ForegroundColor Yellow
