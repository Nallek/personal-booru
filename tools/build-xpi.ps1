<#
.SYNOPSIS
    Packs browser/extension/ into unsigned browser/dist/add-to-booru.xpi with forward-slash ZIP entries.
#>
[CmdletBinding()]
param(
    [string]$SourceDir = "",
    [string]$OutFile = ""
)

$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path

if (-not $SourceDir) {
    $SourceDir = Join-Path $repoRoot "browser\extension"
}
if (-not $OutFile) {
    $OutFile = Join-Path $repoRoot "browser\dist\add-to-booru.xpi"
}

$srcFull = (Resolve-Path $SourceDir).Path.TrimEnd('\')
$outDir = Split-Path -Parent $OutFile
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$tmpFile = "$OutFile.tmp.$PID"
if (Test-Path $tmpFile) {
    Remove-Item -Force $tmpFile
}

$files = Get-ChildItem -Path $srcFull -Recurse -File | Where-Object {
    $_.Name -notlike "*.test.mjs" -and $_.Name -notlike "*.test.js"
} | Sort-Object FullName

$zip = [System.IO.Compression.ZipFile]::Open($tmpFile, [System.IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($f in $files) {
        $rel = $f.FullName.Substring($srcFull.Length).TrimStart('\', '/').Replace('\', '/')
        [void][System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile(
            $zip,
            $f.FullName,
            $rel,
            [System.IO.Compression.CompressionLevel]::Optimal
        )
    }
} finally {
    $zip.Dispose()
}

if (Test-Path $OutFile) {
    Remove-Item -Force $OutFile
}
Move-Item -Force $tmpFile $OutFile

Write-Output "XPI_BUILT=$OutFile"
exit 0
