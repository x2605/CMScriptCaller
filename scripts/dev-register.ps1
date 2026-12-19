# Registers the build in .\dist for the current user straight from its manifest, without a
# signature and without the installer. For trying out a build you made yourself.
#
#   .\build.ps1
#   .\scripts\dev-register.ps1             register (replaces any registration you already have)
#   .\scripts\dev-register.ps1 -Remove     remove it again
#
# Needs Developer Mode (Settings > System > For developers), which is what lets Windows accept an
# unsigned package. dist\app becomes the package's external location, so leave it in place.
#
# (ASCII only on purpose: Windows PowerShell 5.1 misreads UTF-8 files without BOM)

param([switch]$Remove)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$manifest = Join-Path $root 'dist\package\AppxManifest.xml'
$app = Join-Path $root 'dist\app'
$packageName = 'x2605.CMScriptCaller'

# Also needed before registering: Windows does not register over the same version with other content.
Get-AppxPackage -Name $packageName | ForEach-Object { Remove-AppxPackage $_.PackageFullName }
if ($Remove) {
    Write-Host 'Removed.'
    return
}

if (-not (Test-Path $manifest)) { throw 'Nothing to register yet. Run .\build.ps1 first.' }
Add-AppxPackage -Register $manifest -ExternalLocation $app
Get-AppxPackage -Name $packageName | Format-List Name, Version, Status
Write-Host 'Registered. If the menu entry does not show up, restart Explorer (or sign out and in).'
