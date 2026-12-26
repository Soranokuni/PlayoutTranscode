<#
.SYNOPSIS
    Fail if a folder is not a whole x64 PlayoutTranscode.

.DESCRIPTION
    Works on what the build puts together and on what the installer has installed. Every program
    and library in it has to be x64, whatever computer built it, and our own exe must not need the
    Visual C++ runtime, which a new PC does not have. The uninstaller is left out: NSIS makes only
    32-bit ones, and they run on x64 Windows.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$Path)
$ErrorActionPreference = "Stop"
$Path = (Resolve-Path -LiteralPath $Path).ProviderPath
$wrong = New-Object System.Collections.Generic.List[string]

# Beside the program, or the page says "web UI not built" and nothing encodes.
$needed = "PlayoutTranscode.exe", "install.ps1", "config.toml.example", "build-info.txt", "LICENSE", "THIRD-PARTY-LICENSES.txt",
    "SHA256SUMS.txt", "web-ui\dist\index.html", "web-ui\dist\fonts\Inter-LICENSE.txt", "Requirements\ffmpeg\bin\ffmpeg.exe",
    "Requirements\ffmpeg\bin\ffprobe.exe", "Requirements\ffmpeg\bin\ffplay.exe", "Requirements\ffmpeg\LICENSE"
foreach ($name in $needed) {
    $file = Get-Item -LiteralPath (Join-Path $Path $name) -ErrorAction SilentlyContinue
    if (-not $file) { $wrong.Add("missing: $name") } elseif ($file.Length -eq 0) { $wrong.Add("empty: $name") }
}
if (-not (Get-ChildItem -Path (Join-Path $Path "web-ui\dist\assets") -Filter *.js -ErrorAction SilentlyContinue)) {
    $wrong.Add("missing: the scripts of the page, web-ui\dist\assets\*.js")
}

# The machine a program is for: `PE\0\0`, at the offset that 0x3C names, and two bytes.
$programs = @(Get-ChildItem -LiteralPath $Path -Recurse -File -Force | Where-Object { $_.Extension -in ".exe", ".dll", ".sys", ".node" -and $_.Name -ne "uninstall.exe" })
foreach ($p in $programs) {
    $s = [IO.File]::OpenRead($p.FullName)
    try {
        $r = New-Object IO.BinaryReader $s
        $machine = 0
        if ($s.Length -gt 0x40 -and $r.ReadUInt16() -eq 0x5A4D) {
            $s.Position = 0x3C; $s.Position = $r.ReadUInt32()
            if ($r.ReadUInt32() -eq 0x4550) { $machine = $r.ReadUInt16() }
        }
        if ($machine -ne 0x8664) { $wrong.Add(("not x64 (0x{0:X4}): {1}" -f $machine, $p.FullName.Substring($Path.Length + 1))) }
    } finally { $s.Dispose() }
}

$exe = Join-Path $Path "PlayoutTranscode.exe"
if (Test-Path -LiteralPath $exe) {
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($exe))
    if ($text -match "(?i)\b(vcruntime\d+(_\d+)?|msvcp\d+)\.dll\0") { $wrong.Add("PlayoutTranscode.exe needs $($Matches[0].Trim([char]0)), which a new PC does not have") }
}

$sums = Join-Path $Path "SHA256SUMS.txt"
if (Test-Path -LiteralPath $sums) {
    foreach ($line in [IO.File]::ReadAllLines($sums)) {
        if (-not $line) { continue }
        $sha, $name = $line -split "  ", 2
        $file = Join-Path $Path $name
        if (-not (Test-Path -LiteralPath $file)) { $wrong.Add("missing: $name") }
        elseif ((Get-FileHash -LiteralPath $file).Hash -ne $sha) { $wrong.Add("changed: $name") }
    }
}

if ($wrong.Count) { throw "$Path is not good:`n  " + (($wrong | Select-Object -Unique) -join "`n  ") }
Write-Host "$Path is whole: $($programs.Count) programs, all x64"
