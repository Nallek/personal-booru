<#
.SYNOPSIS
  Builds a self-contained single-file PersonalBooru portable executable (and optional NSIS installer).
  Helper binaries (lb-mount-host.exe, lb-add.exe, lb-tagd.exe) and worker/lbtagger/*.py are
  automatically gzip-embedded inside the resulting single .exe.
#>
param(
    [switch]$WithInstaller
)

$ErrorActionPreference = "Stop"
$RepoRoot = Split-Path -Parent $PSScriptRoot
Set-Location $RepoRoot

$ver = (Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
Write-Host "Building Personal Booru v$ver (single-file release)..." -ForegroundColor Cyan

$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
function Invoke-Cargo([string]$ArgsLine) {
    if (Test-Path $vcvars) {
        cmd /c "`"$vcvars`" >nul && cargo $ArgsLine"
    } else {
        cmd /c "cargo $ArgsLine"
    }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo $ArgsLine failed with exit code $LASTEXITCODE"
    }
}

Write-Host "[1/3] Building embedded helpers (lb-mount-host, lb-add, lb-tagd)..." -ForegroundColor Yellow
Invoke-Cargo "build --release -p lb-mount-host -p lb-add"

Write-Host "[2/3] Building self-contained single-file locked-booru.exe..." -ForegroundColor Yellow
Invoke-Cargo "build --release -p locked-booru"

$distDir = Join-Path $RepoRoot "dist"
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
$portable = Join-Path $distDir "PersonalBooru-v$ver-win64-portable.exe"
Copy-Item -Force (Join-Path $RepoRoot "target\release\locked-booru.exe") $portable

$mb = [math]::Round((Get-Item $portable).Length / 1MB, 2)
$sha = (Get-FileHash -Algorithm SHA256 $portable).Hash.ToLower()
Write-Host "[3/3] Built single-file portable exe:" -ForegroundColor Green
Write-Host "      Path:   $portable"
Write-Host "      Size:   $mb MB"
Write-Host "      SHA256: $sha"

if ($WithInstaller) {
    Write-Host "Building NSIS single-file installer..." -ForegroundColor Yellow
    Push-Location (Join-Path $RepoRoot "app\src-tauri")
    try {
        Invoke-Cargo "tauri build --bundles nsis"
    } finally {
        Pop-Location
    }
    $nsis = Get-ChildItem (Join-Path $RepoRoot "target\release\bundle\nsis\*.exe") | Select-Object -First 1
    if ($nsis) {
        $setup = Join-Path $distDir "PersonalBooru-v$ver-win64-setup.exe"
        Copy-Item -Force $nsis.FullName $setup
        $smb = [math]::Round((Get-Item $setup).Length / 1MB, 2)
        Write-Host "Built NSIS installer: $setup ($smb MB)" -ForegroundColor Green
    }
}
