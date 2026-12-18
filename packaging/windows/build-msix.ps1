<#
.SYNOPSIS
  Build and package Pulse AI for Windows 11 & Microsoft Store (.msix).
.DESCRIPTION
  Compiles the Rust/Tauri release binary, stages the MSIX layout with Store
  assets and AppxManifest.xml, packs an upload-ready .msix via MakeAppx.exe,
  and optionally signs it for local sideload testing.
.EXAMPLE
  .\packaging\windows\build-msix.ps1
.EXAMPLE
  .\packaging\windows\build-msix.ps1 -Publisher "CN=YOUR-PARTNER-CENTER-ID" -IdentityName "12345metaPhasicGroup.PulseAI"
.EXAMPLE
  .\packaging\windows\build-msix.ps1 -SignCertPfx .\dev-cert.pfx -SignCertPassword "secret"
#>

param(
  [string]$Version = "1.2.0.0",
  [string]$Arch = "x64",
  [string]$IdentityName = "",
  [string]$Publisher = "",
  [string]$SignCertPfx = "",
  [string]$SignCertPassword = "",
  [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$OutDir   = Join-Path $RepoRoot "target\msix"
$StageDir = Join-Path $OutDir "stage"
$MsixFile = Join-Path $OutDir "PulseAI-$Version-$Arch.msix"

function Find-WinSdkTool([string]$ToolName) {
  $cmd = Get-Command $ToolName -ErrorAction SilentlyContinue
  if ($cmd) { return $cmd.Source }
  $kits = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
  if (Test-Path $kits) {
    $found = Get-ChildItem -Path $kits -Filter $ToolName -Recurse -ErrorAction SilentlyContinue |
      Where-Object { $_.FullName -match "\\x64\\" } |
      Sort-Object FullName -Descending |
      Select-Object -First 1
    if ($found) { return $found.FullName }
  }
  throw "Could not locate $ToolName. Install the Windows 10/11 SDK."
}

Push-Location $RepoRoot
try {
  if (-not $SkipBuild) {
    # Native tools (cargo) write progress to stderr; under PS 5.1 with
    # $ErrorActionPreference="Stop" that becomes a terminating
    # NativeCommandError. Relax it around native calls and check exit codes.
    Write-Host "==> Running Rust workspace tests..." -ForegroundColor Cyan
    $ErrorActionPreference = "Continue"
    cargo test --workspace
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed ($LASTEXITCODE)" }

    Write-Host "==> Building Pulse AI release binary..." -ForegroundColor Cyan
    cargo build --release -p pulse-app
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    $ErrorActionPreference = "Stop"
  }

  $ExeSrc = Join-Path $RepoRoot "target\release\pulse-app.exe"
  if (-not (Test-Path $ExeSrc)) {
    throw "Release binary not found at $ExeSrc"
  }

  Write-Host "==> Staging MSIX layout at $StageDir..." -ForegroundColor Cyan
  if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
  New-Item -ItemType Directory -Path (Join-Path $StageDir "Assets") | Out-Null

  Copy-Item $ExeSrc (Join-Path $StageDir "PulseAI.exe")
  Copy-Item (Join-Path $PSScriptRoot "Assets\*") (Join-Path $StageDir "Assets")

  $manifestXml = Get-Content -Raw (Join-Path $PSScriptRoot "AppxManifest.xml")
  # Rewrite Identity attributes only. The old unscoped -replace was
  # case-insensitive and also matched version="1.0" in the XML declaration
  # and the Version= inside MinVersion=/MaxVersionTested=, corrupting the
  # manifest (MakeAppx C00CEE40). [regex]::Replace is case-sensitive and
  # each pattern below is anchored to the <Identity> tag.
  $manifestXml = [regex]::Replace($manifestXml, '(<Identity\b[^>]*?\bVersion=")[^"]+(")', "`${1}$Version`${2}")
  $manifestXml = [regex]::Replace($manifestXml, '(<Identity\b[^>]*?\bProcessorArchitecture=")[^"]+(")', "`${1}$Arch`${2}")
  if ($IdentityName) {
    $manifestXml = [regex]::Replace($manifestXml, '(<Identity\b[^>]*?\bName=")[^"]+(")', "`${1}$IdentityName`${2}")
  }
  if ($Publisher) {
    $manifestXml = [regex]::Replace($manifestXml, '(<Identity\b[^>]*?\bPublisher=")[^"]+(")', "`${1}$Publisher`${2}")
  }
  Set-Content -Path (Join-Path $StageDir "AppxManifest.xml") -Value $manifestXml -Encoding UTF8

  $MakeAppx = Find-WinSdkTool "makeappx.exe"
  if (Test-Path $MsixFile) { Remove-Item -Force $MsixFile }
  Write-Host "==> Packing MSIX: $MsixFile" -ForegroundColor Cyan
  $ErrorActionPreference = "Continue"
  & $MakeAppx pack /d $StageDir /p $MsixFile /o
  if ($LASTEXITCODE -ne 0) { throw "MakeAppx pack failed ($LASTEXITCODE)" }
  $ErrorActionPreference = "Stop"

  if ($SignCertPfx) {
    $SignTool = Find-WinSdkTool "signtool.exe"
    Write-Host "==> Signing MSIX for local sideload testing..." -ForegroundColor Cyan
    $signArgs = @("sign", "/fd", "SHA256", "/f", $SignCertPfx)
    if ($SignCertPassword) { $signArgs += @("/p", $SignCertPassword) }
    $signArgs += @("/tr", "http://timestamp.digicert.com", "/td", "SHA256", $MsixFile)
    $ErrorActionPreference = "Continue"
    & $SignTool @signArgs
    if ($LASTEXITCODE -ne 0) { throw "SignTool failed ($LASTEXITCODE)" }
    $ErrorActionPreference = "Stop"
  } else {
    Write-Host "==> Unsigned MSIX ready for Microsoft Store Partner Center upload (Store signs automatically)." -ForegroundColor Green
  }

  Write-Host "==> Done! Package: $MsixFile" -ForegroundColor Green
} finally {
  Pop-Location
}
