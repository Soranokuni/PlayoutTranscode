<#
.SYNOPSIS
    One text file with the licence of everything that is in the shipped program and its page.

.DESCRIPTION
    The crates that are linked for x64 Windows (not the ones that only build or test) and the npm
    packages that are not `dev`. A package that carries no licence file is listed with the name of
    its licence. Needs the crates fetched and `web-ui\node_modules` installed.
#>
[CmdletBinding()]
param([Parameter(Mandatory)][string]$To)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

$meta = & cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc --manifest-path (Join-Path $root "Cargo.toml")
if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed" }
$meta = ($meta -join "") | ConvertFrom-Json
$nodes = @{}; foreach ($n in $meta.resolve.nodes) { $nodes[$n.id] = $n }
$linked = New-Object System.Collections.Generic.HashSet[string]
$todo = New-Object System.Collections.Generic.Queue[string]
$todo.Enqueue($meta.resolve.root)
while ($todo.Count) {
    $id = $todo.Dequeue()
    if (-not $linked.Add($id)) { continue }
    foreach ($d in $nodes[$id].deps) {
        # `kind` is null for a normal dependency.
        if (@($d.dep_kinds | Where-Object { -not $_.kind }).Count) { $todo.Enqueue($d.pkg) }
    }
}

$parts = New-Object System.Collections.Generic.List[object]
foreach ($p in $meta.packages) {
    if (-not $linked.Contains($p.id) -or $p.id -eq $meta.resolve.root) { continue }
    $parts.Add([pscustomobject]@{ Name = $p.name; Version = $p.version; License = $p.license; From = $p.repository; Dir = Split-Path $p.manifest_path })
}
$crates = $parts.Count
$lock = [IO.File]::ReadAllText((Join-Path $root "web-ui\package-lock.json")) -replace '"":\s*\{', '"(root)": {' | ConvertFrom-Json
foreach ($p in $lock.packages.PSObject.Properties) {
    if ($p.Name -eq "(root)" -or $p.Value.dev) { continue }
    $dir = Join-Path $root "web-ui\$($p.Name)"
    if (-not (Test-Path -LiteralPath $dir)) { throw "$dir is not there: run npm ci in web-ui first" }
    $name = $p.Name -replace '^.*node_modules/', ''
    $parts.Add([pscustomobject]@{ Name = $name; Version = $p.Value.version; License = $p.Value.license; From = "npm"; Dir = $dir })
}
if ($crates -lt 50 -or $parts.Count -eq $crates) { throw "Only $crates crates and $($parts.Count - $crates) npm packages: something was not read" }

# Many crates carry the very same text: it is printed once, under all their names.
$texts = [ordered]@{}
foreach ($p in $parts | Sort-Object Name, Version) {
    $files = @(Get-ChildItem -LiteralPath $p.Dir -File | Where-Object { $_.Name -match '^(LICEN[SC]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)' } | Sort-Object Name)
    $who = "$($p.Name) $($p.Version) ($(if ($p.License) { $p.License } else { 'see below' }))"
    if (-not $files) { $files = @($null) }
    foreach ($f in $files) {
        $text = if ($f) { ([IO.File]::ReadAllText($f.FullName) -replace "`r`n", "`n").Trim() } else { "No licence file in the package. Its licence is $($p.License). $($p.From)" }
        if (-not $texts.Contains($text)) { $texts[$text] = New-Object System.Collections.Generic.List[string] }
        if (-not $texts[$text].Contains($who)) { $texts[$text].Add($who) }
    }
}

$out = New-Object Text.StringBuilder
[void]$out.AppendLine("PlayoutTranscode contains the software below. Beside it, and not linked with it, comes FFmpeg:")
[void]$out.AppendLine("its licence (GPL) and where its source is are in Requirements\ffmpeg (LICENSE, README.txt).")
[void]$out.AppendLine("The fonts of the page have theirs in web-ui\dist\fonts.")
foreach ($t in $texts.Keys) {
    [void]$out.AppendLine("`n" + ("=" * 78))
    foreach ($who in $texts[$t]) { [void]$out.AppendLine($who) }
    [void]$out.AppendLine(("-" * 78) + "`n" + $t)
}
[IO.File]::WriteAllText($To, ($out.ToString() -replace "`r?`n", "`r`n"), (New-Object Text.UTF8Encoding $false))
Write-Host "$crates crates and $($parts.Count - $crates) npm packages in $To"
