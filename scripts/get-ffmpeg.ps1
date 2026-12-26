<#
.SYNOPSIS
    Put the FFmpeg that this version is pinned to into a folder.

.DESCRIPTION
    The address and the SHA-256 are the ones in `src/bootstrap.rs`, which the service itself
    downloads by. They are written nowhere else. A file with another hash is deleted and the
    script fails. The build of the installer and the CI both come through here.

.PARAMETER To
    Gets `bin\` with ffmpeg, ffprobe and ffplay, and the LICENSE and README.txt of FFmpeg.

.PARAMETER Cache
    A folder that keeps the archive between runs. Its hash is checked every time.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$To,
    [string]$Cache = (Join-Path ([IO.Path]::GetTempPath()) "playout-transcode-ffmpeg")
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"

$code = [IO.File]::ReadAllText((Join-Path $PSScriptRoot "..\src\bootstrap.rs"))
function Get-Pinned($name, $pattern) {
    $found = [regex]::Matches($code, "(?s)const ${name}: &str =\s*`"($pattern)`"")
    if ($found.Count -ne 1) { throw "src/bootstrap.rs does not name one $name" }
    $found[0].Groups[1].Value
}
$url = Get-Pinned "FFMPEG_DOWNLOAD_URL" "https://[^`"]+\.zip"
$sha = Get-Pinned "FFMPEG_DOWNLOAD_SHA256" "[0-9a-f]{64}"

New-Item -ItemType Directory -Force $Cache, $To | Out-Null
$zip = Join-Path $Cache ([IO.Path]::GetFileName($url))
if (-not (Test-Path -LiteralPath $zip)) {
    Write-Host "Downloading $url"
    for ($try = 1; ; $try++) {
        try { Invoke-WebRequest $url -OutFile "$zip.part" -UseBasicParsing; break }
        catch { if ($try -ge 5) { throw }; Write-Host "  again: $_"; Start-Sleep -Seconds 10 }
    }
    Move-Item -LiteralPath "$zip.part" $zip -Force
}
$is = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
if ($is -ne $sha) {
    Remove-Item -LiteralPath $zip
    throw "FFmpeg is not the file that src/bootstrap.rs is pinned to. Expected $sha, got $is. The file was deleted: run this again."
}

# Only what is needed, straight out of the archive.
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    foreach ($name in "bin/ffmpeg.exe", "bin/ffprobe.exe", "bin/ffplay.exe", "LICENSE", "README.txt") {
        $entry = @($archive.Entries | Where-Object { $_.FullName -match "^[^/]+/$([regex]::Escape($name))$" })
        if ($entry.Count -ne 1) { throw "The FFmpeg archive has no $name" }
        $file = Join-Path $To $name
        New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
        [IO.Compression.ZipFileExtensions]::ExtractToFile($entry[0], $file, $true)
    }
} finally { $archive.Dispose() }
Write-Host "FFmpeg ($sha) is in $To"
