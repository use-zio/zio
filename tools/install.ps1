<#
.SYNOPSIS
  Install Zio (or zio-lsp / zio-mcp) from GitHub Releases on Windows.

.EXAMPLE
  .\tools\install.ps1 -Version 0.1.0-rc.3 -AddToPath
#>
[CmdletBinding()]
param(
  [string]$Version = $env:ZIO_VERSION,
  [ValidateSet("zio", "zio-lsp", "zio-mcp")]
  [string]$Component = $(if ($env:ZIO_COMPONENT) { $env:ZIO_COMPONENT } else { "zio" }),
  [string]$InstallDir = $(if ($env:ZIO_INSTALL_DIR) { $env:ZIO_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "zio" }),
  [string]$Repo = $(if ($env:ZIO_REPO) { $env:ZIO_REPO } else { "use-zio/zio" }),
  [switch]$AddToPath
)

$ErrorActionPreference = "Stop"

$TagPrefix = switch ($Component) {
  "zio"     { "v" }
  "zio-lsp" { "lsp-v" }
  "zio-mcp" { "mcp-v" }
}

if ([Environment]::Is64BitOperatingSystem -eq $false) {
  throw "Unsupported architecture: Zio Windows releases require 64-bit x86_64."
}
$Target = "x86_64-pc-windows-msvc"

if ([string]::IsNullOrWhiteSpace($Version)) {
  $releases = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases?per_page=30" -Headers @{ "User-Agent" = "zio-installer" }
  $match = $releases | Where-Object { -not $_.draft -and $_.tag_name.StartsWith($TagPrefix) } | Select-Object -First 1
  if (-not $match) {
    throw "No published GitHub release found for $Component (prefix $TagPrefix); pass -Version explicitly."
  }
  $Tag = $match.tag_name
} else {
  if ($Version.StartsWith($TagPrefix)) {
    $Tag = $Version
  } elseif ($Version.StartsWith("v")) {
    $Tag = "$TagPrefix$($Version.Substring(1))"
  } else {
    $Tag = "$TagPrefix$Version"
  }
}

$CleanVersion = $Tag.Substring($TagPrefix.Length)
$ArchiveBase = "$Component-$CleanVersion-$Target"
$ArchiveFile = "$ArchiveBase.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"

$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("zio-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TmpDir | Out-Null

try {
  Write-Host "Installing $Component $CleanVersion ($Target)..."
  $ArchivePath = Join-Path $TmpDir $ArchiveFile
  $ShaPath = Join-Path $TmpDir "$ArchiveFile.sha256"

  Invoke-WebRequest -Uri "$BaseUrl/$ArchiveFile" -OutFile $ArchivePath
  Invoke-WebRequest -Uri "$BaseUrl/$ArchiveFile.sha256" -OutFile $ShaPath

  $ExpectedHash = ((Get-Content -Raw $ShaPath).Trim() -split '\s+')[0].ToLowerInvariant()
  $ActualHash = (Get-FileHash -Path $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
  if ($ExpectedHash -ne $ActualHash) {
    throw "SHA-256 mismatch for $ArchiveFile`n  expected: $ExpectedHash`n  actual:   $ActualHash"
  }

  $ExtractRoot = Join-Path $TmpDir "extracted"
  Expand-Archive -Path $ArchivePath -DestinationPath $ExtractRoot -Force
  $Extracted = Join-Path $ExtractRoot $ArchiveBase
  if (-not (Test-Path $Extracted)) {
    throw "Unexpected archive layout: missing $ArchiveBase"
  }

  New-Item -ItemType Directory -Path (Join-Path $InstallDir "bin") -Force | Out-Null
  Copy-Item -Path (Join-Path $Extracted "bin\*") -Destination (Join-Path $InstallDir "bin") -Recurse -Force
  if (Test-Path (Join-Path $Extracted "share")) {
    New-Item -ItemType Directory -Path (Join-Path $InstallDir "share") -Force | Out-Null
    Copy-Item -Path (Join-Path $Extracted "share\*") -Destination (Join-Path $InstallDir "share") -Recurse -Force
  }
  if (Test-Path (Join-Path $Extracted "manifest.json")) {
    Copy-Item -Path (Join-Path $Extracted "manifest.json") -Destination (Join-Path $InstallDir "manifest-$Component.json") -Force
  }

  $BinDir = Join-Path $InstallDir "bin"
  if ($AddToPath) {
    $CurrentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    $Entries = @()
    if ($CurrentUserPath) { $Entries = $CurrentUserPath -split ';' }
    if ($Entries -notcontains $BinDir) {
      $NewPath = if ($CurrentUserPath) { "$BinDir;$CurrentUserPath" } else { $BinDir }
      [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
      Write-Host "Added $BinDir to User PATH."
    }
  }

  Write-Host ""
  Write-Host "Installed $Component $CleanVersion to $InstallDir"
  if ($Component -eq "zio" -and (Test-Path (Join-Path $BinDir "zio-env.ps1"))) {
    Write-Host "Load Zio in your current PowerShell session:"
    Write-Host "  . `"$BinDir\zio-env.ps1`""
  } else {
    Write-Host "Add to your PATH:"
    Write-Host "  `$env:PATH = `"$BinDir;`$env:PATH`""
  }
} finally {
  Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
