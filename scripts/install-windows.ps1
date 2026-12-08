<#
.SYNOPSIS
    Installs Bulldog Complements OpenFX (.ofx.bundle) plugins on Windows.
.DESCRIPTION
    Copies every *.ofx.bundle directory from -SourceDir (default: ./dist or current
    extracted archive directory) into the standard OpenFX plugin directory
    (default: C:\Program Files\Common Files\OFX\Plugins).
.PARAMETER SourceDir
    Directory containing Bulldog*.ofx.bundle folders.
.PARAMETER TargetDir
    Destination OpenFX plugin directory.
.PARAMETER DryRun
    Prints the actions that would be performed without modifying files.
#>
[CmdletBinding()]
param(
    [string]$SourceDir = "",
    [string]$TargetDir = "C:\Program Files\Common Files\OFX\Plugins",
    [switch]$DryRun
)

$ErrorActionPreference = "Stop"

if ([string]::IsNullOrWhiteSpace($SourceDir)) {
    $scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
    $candidates = @(
        (Join-Path $scriptRoot "..\dist"),
        $scriptRoot,
        (Get-Location).Path
    )
    foreach ($cand in $candidates) {
        if ((Test-Path $cand) -and @(Get-ChildItem -Path $cand -Directory -Filter "Bulldog*.ofx.bundle").Count -gt 0) {
            $SourceDir = (Resolve-Path $cand).Path
            break
        }
    }
}

if ([string]::IsNullOrWhiteSpace($SourceDir) -or -not (Test-Path $SourceDir)) {
    throw "Could not find Bulldog*.ofx.bundle directories. Pass -SourceDir explicitly or run `bulldog_packager package --profile release --out-dir dist` first."
}

$bundles = Get-ChildItem -Path $SourceDir -Directory -Filter "Bulldog*.ofx.bundle" | Sort-Object Name
if ($bundles.Count -eq 0) {
    throw "No Bulldog*.ofx.bundle directories found in '$SourceDir'."
}

Write-Host "Installing $($bundles.Count) Bulldog Complements OpenFX bundles:"
Write-Host "  Source: $SourceDir"
Write-Host "  Target: $TargetDir"

if (-not $DryRun) {
    if (-not (Test-Path $TargetDir)) {
        New-Item -ItemType Directory -Path $TargetDir -Force | Out-Null
    }
}

foreach ($bundle in $bundles) {
    $dest = Join-Path $TargetDir $bundle.Name
    if ($DryRun) {
        Write-Host "  [DryRun] Would install $($bundle.Name) -> $dest"
        continue
    }
    if (Test-Path $dest) {
        Remove-Item -Path $dest -Recurse -Force
    }
    Copy-Item -Path $bundle.FullName -Destination $dest -Recurse -Force
    Write-Host "  Installed $($bundle.Name)"
}

Write-Host "Done. Restart your OpenFX host (DaVinci Resolve, VEGAS Pro, Natron, etc.) to scan the updated bundles."
