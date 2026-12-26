<#
.SYNOPSIS
    Put together everything that is installed on a broadcast PC, for x64 Windows.

.DESCRIPTION
    The result is x64 on whatever computer it is built. Versions come from the lock files and from
    `src/bootstrap.rs`, never from "the latest". Whatever is missing stops the build.

    dist\PlayoutTranscode-Setup-<version>-x64.exe   the installer, and its SHA-256 beside it
    dist\installer   what goes to the PC, with SHA256SUMS.txt
    dist\symbols     the .pdb of the same build, to read a crash report with. Not shipped.

    Nothing is uploaded. The repository is public: the result stays on this computer.

.PARAMETER SignCommand
    Off. For the day there is a certificate: a command line in which {0} is the file to sign.

    The program and the installer are signed. The uninstaller is not: it is made inside the installer.

.PARAMETER FfmpegCache
    Where the archive of FFmpeg stays between builds.
#>
[CmdletBinding()]
param(
    [string]$SignCommand = "",
    [string]$FfmpegCache = (Join-Path ([IO.Path]::GetTempPath()) "playout-transcode-ffmpeg")
)

$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
$target = "x86_64-pc-windows-msvc"
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root
$out = Join-Path $root "dist\installer"
$symbols = Join-Path $root "dist\symbols"

function Step($text) { Write-Host "==> $text" -ForegroundColor Cyan }
function Invoke-Tool($what, [scriptblock]$run) {
    & $run
    if ($LASTEXITCODE -ne 0) { throw "$what failed with exit code $LASTEXITCODE" }
}
function Write-Text($file, $text) { [IO.File]::WriteAllText($file, ($text -replace "`r?`n", "`r`n"), (New-Object Text.UTF8Encoding $false)) }

Step "Looking for the tools"
$version = [regex]::Match([IO.File]::ReadAllText("$root\Cargo.toml"), '(?m)^version = "([^"]+)"').Groups[1].Value
if (-not $version) { throw "No version in Cargo.toml" }
$tools = @{ cargo = "https://rustup.rs"; rustup = "https://rustup.rs"; npm = "https://nodejs.org"; git = "https://git-scm.com" }
foreach ($tool in $tools.Keys) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) { throw "$tool is not installed ($($tools[$tool]))" }
}
if ((& rustup target list --installed) -notcontains $target) {
    throw "Rust cannot build for x64 Windows here yet. Run in this folder: rustup target add $target"
}
# On the PATH, where its own installer puts it, or where Tauri keeps one (a PC that builds Aether has it).
$makensis = @((Get-Command makensis -ErrorAction SilentlyContinue).Source, "${env:ProgramFiles(x86)}\NSIS\makensis.exe", "$env:LOCALAPPDATA\tauri\NSIS\makensis.exe") |
    Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if (-not $makensis) { throw "NSIS is not installed (https://nsis.sourceforge.io)" }
$commit = & git rev-parse HEAD
if ($LASTEXITCODE -ne 0) { throw "This is not a git checkout, so nobody could say later what was built" }
if (& git status --porcelain --untracked-files=no) { $commit += " with local changes"; Write-Warning "There are local changes: build-info.txt will say so" }
Write-Host "PlayoutTranscode $version, $commit"

foreach ($dir in $out, $symbols) {
    if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    New-Item -ItemType Directory $dir | Out-Null
}

Step "FFmpeg"
& "$PSScriptRoot\get-ffmpeg.ps1" -To "$out\Requirements\ffmpeg" -Cache $FfmpegCache

Step "The page"
Push-Location web-ui
try {
    Invoke-Tool "npm ci" { npm ci --no-audit --no-fund }
    if (Test-Path -LiteralPath dist) { Remove-Item -LiteralPath dist -Recurse -Force }
    Invoke-Tool "The build of the page" { npm run build }
} finally { Pop-Location }
New-Item -ItemType Directory "$out\web-ui" | Out-Null
Copy-Item -LiteralPath web-ui\dist "$out\web-ui\dist" -Recurse

Step "The service, for x64"
Invoke-Tool "cargo build" { cargo build --release --locked --target $target }
Copy-Item -LiteralPath "target\$target\release\PlayoutTranscode.exe" $out
Copy-Item -LiteralPath "target\$target\release\PlayoutTranscode.pdb" $symbols
if ($SignCommand) { Invoke-Tool "Signing" { cmd.exe /d /c ($SignCommand -f "`"$out\PlayoutTranscode.exe`"") } }

Step "What goes beside it"
Write-Text "$out\LICENSE" ([IO.File]::ReadAllText("$root\LICENSE"))
# With the mark of UTF-8, or Windows PowerShell does not read its Greek.
[IO.File]::WriteAllText("$out\install.ps1", ([IO.File]::ReadAllText("$root\installer\install.ps1") -replace "`r?`n", "`r`n"), (New-Object Text.UTF8Encoding $true))
# The example is the one in README.md, which a test holds to the real settings. It is only for
# reading: the service writes its own config.toml if there is none.
$example = [regex]::Match([IO.File]::ReadAllText("$root\README.md"), '(?s)```toml\r?\n(.*?)```')
if (-not $example.Success) { throw "README.md has no block with the settings" }
Write-Text "$out\config.toml.example" $example.Groups[1].Value
& "$PSScriptRoot\collect-licenses.ps1" -To "$out\THIRD-PARTY-LICENSES.txt"
Write-Text "$out\build-info.txt" "PlayoutTranscode $version`ncommit $commit`ntarget $target`n$(& rustc --version)`n"

Step "Checking it"
$sums = foreach ($f in Get-ChildItem -LiteralPath $out -Recurse -File | Sort-Object FullName) {
    "{0}  {1}" -f (Get-FileHash -LiteralPath $f.FullName).Hash.ToLowerInvariant(), $f.FullName.Substring($out.Length + 1)
}
Write-Text "$out\SHA256SUMS.txt" (($sums -join "`n") + "`n")
& "$PSScriptRoot\check-payload.ps1" $out

Step "The installer"
$setup = Join-Path $root "dist\PlayoutTranscode-Setup-$version-x64.exe"
foreach ($file in $setup, "$setup.sha256") { if (Test-Path -LiteralPath $file) { Remove-Item -LiteralPath $file } }
# A warning is an error: one of them means that something is not in it.
Invoke-Tool "makensis" { & $makensis /V2 /WX /INPUTCHARSET UTF8 "/XOutFile `"$setup`"" installer\PlayoutTranscode.nsi }
if (-not (Test-Path -LiteralPath $setup)) { throw "makensis made no $setup" }
if ($SignCommand) { Invoke-Tool "Signing" { cmd.exe /d /c ($SignCommand -f "`"$setup`"") } }
Write-Text "$setup.sha256" "$((Get-FileHash -LiteralPath $setup).Hash.ToLowerInvariant())  $(Split-Path -Leaf $setup)`n"
Write-Host "Ready: $setup ($([int]((Get-Item -LiteralPath $setup).Length / 1MB)) MB)" -ForegroundColor Green
