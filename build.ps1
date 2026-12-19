# Builds everything and produces the installer: dist\CMScriptCaller-<version>-x64.msi
#
#   .\build.ps1                          build without signing
#   .\build.ps1 -Thumbprint <sha1>       build and sign with that certificate (CurrentUser\My)
#
# Needs: the Rust toolchain, the Windows SDK (makeappx, signtool) and the WiX toolset
# (dotnet tool install --global wix).
#
# Windows registers a package only when it is signed, so an unsigned build produces an installer
# that cannot complete. Use it to check that everything builds, and scripts\dev-register.ps1 to
# try the result on your own machine.
#
# (ASCII only on purpose: Windows PowerShell 5.1 misreads UTF-8 files without BOM)

param(
    # SHA1 thumbprint of a code signing certificate in CurrentUser\My. Its subject must equal the
    # Publisher attribute in package\AppxManifest.xml.
    [string]$Thumbprint,
    # The RFC 3161 timestamp server that countersigns the signatures. Only contacted when signing.
    [string]$TimestampUrl = 'http://timestamp.digicert.com'
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$dist = Join-Path $root 'dist'
$app = Join-Path $dist 'app'            # what the installer puts into the install folder
$package = Join-Path $dist 'package'    # what goes into the msix

function Find-SdkTool([string]$name) {
    $bin = "${env:ProgramFiles(x86)}\Windows Kits\10\bin"
    $found = Get-ChildItem $bin -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        ForEach-Object { Join-Path $_.FullName "x64\$name" } |
        Where-Object { Test-Path $_ } |
        Select-Object -First 1
    if (-not $found) { throw "$name not found. Install the Windows SDK." }
    return $found
}

# A registered build keeps its DLL open in dllhost.exe for a short while after the menu was used,
# so retry a little.
function Copy-WithRetry([string[]]$source, [string]$destination) {
    for ($attempt = 1; ; $attempt++) {
        try {
            Copy-Item $source $destination -Recurse -Force
            return
        }
        catch {
            if ($attempt -ge 20) {
                throw "Cannot overwrite files in $destination (still loaded by dllhost.exe?). $_"
            }
            Start-Sleep -Milliseconds 500
        }
    }
}

Push-Location $root
try {
    # 1. version: Cargo.toml is the single place it is written down
    # --locked: fail instead of rewriting Cargo.lock, so that a build never changes a tracked file.
    # (After changing the version in Cargo.toml, run 'cargo update --workspace' and commit both files.)
    $metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $version = ($metadata.packages | Where-Object { $_.name -eq 'cmscript_caller' }).version
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "Version '$version' must be plain major.minor.patch: the package and the installer take numbers only."
    }
    Write-Host "Building CMScriptCaller $version"

    # 2. compile
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' }
}
finally { Pop-Location }

# 3. install folder content
New-Item -ItemType Directory -Force $app | Out-Null
foreach ($stale in (Join-Path $app 'Assets'), (Join-Path $app 'examples'), $package) {
    if (Test-Path $stale) { Remove-Item $stale -Recurse -Force }
}
Copy-WithRetry @(
    (Join-Path $root 'target\release\cmscript_caller.dll'),
    (Join-Path $root 'target\release\cmscript_caller_host.exe')
) $app
Copy-Item (Join-Path $root 'package\Assets') (Join-Path $app 'Assets') -Recurse
Copy-Item (Join-Path $root 'examples') (Join-Path $app 'examples') -Recurse

# 4. msix content: the manifest with the version stamped in, and the logos.
#    The binaries are not packed; they stay in the install folder (the external location).
New-Item -ItemType Directory -Force $package | Out-Null
Copy-Item (Join-Path $root 'package\Assets') (Join-Path $package 'Assets') -Recurse
$manifest = [System.IO.File]::ReadAllText((Join-Path $root 'package\AppxManifest.xml'))
$placeholder = 'Version="0.0.0.0"'
if (($manifest -split [regex]::Escape($placeholder)).Count -ne 2) {
    throw "package\AppxManifest.xml must contain $placeholder exactly once."
}
[System.IO.File]::WriteAllText(
    (Join-Path $package 'AppxManifest.xml'),
    $manifest.Replace($placeholder, "Version=`"$version.0`""))

# 5. pack
$msix = Join-Path $app 'CMScriptCaller.msix'
$makeappx = Find-SdkTool 'makeappx.exe'
& $makeappx pack /o /nv /d $package /p $msix | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'makeappx failed' }

# 6. sign what the installer carries. This has to happen before the installer is built, because
#    it embeds these files. (One signtool run for all three: a hardware token then asks for its
#    PIN once, not once per file.)
#    The signatures get a timestamp, so that they stay valid after the certificate has expired.
if ($Thumbprint) {
    $signtool = Find-SdkTool 'signtool.exe'
    & $signtool sign /fd SHA256 /td SHA256 /tr $TimestampUrl /sha1 $Thumbprint `
        (Join-Path $app 'cmscript_caller.dll') `
        (Join-Path $app 'cmscript_caller_host.exe') `
        $msix | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'signtool failed' }
}

# 7. installer
$wixVersion = ((wix --version) -split '\+')[0]
if (-not $wixVersion) { throw 'wix not found. Run: dotnet tool install --global wix' }
foreach ($extension in 'WixToolset.Util.wixext', 'WixToolset.UI.wixext') {
    if (-not ((wix extension list -g) -match [regex]::Escape($extension))) {
        wix extension add -g "$extension/$wixVersion"
        if ($LASTEXITCODE -ne 0) { throw "Cannot add the WiX extension $extension." }
    }
}
$msi = Join-Path $dist "CMScriptCaller-$version-x64.msi"
wix build -arch x64 -ext WixToolset.Util.wixext -ext WixToolset.UI.wixext `
    -d "Version=$version" -d "AppDir=$app" `
    -b (Join-Path $root 'installer') `
    -o $msi (Join-Path $root 'installer\Package.wxs')
if ($LASTEXITCODE -ne 0) { throw 'wix build failed' }
# The .wixpdb next to the msi is only useful for building patches
Remove-Item ([System.IO.Path]::ChangeExtension($msi, '.wixpdb')) -ErrorAction SilentlyContinue

# 8. sign the installer itself
if ($Thumbprint) {
    & $signtool sign /fd SHA256 /td SHA256 /tr $TimestampUrl /sha1 $Thumbprint $msi | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'signtool failed' }
}

Write-Host ''
Write-Host "Done: $msi"
if (-not $Thumbprint) {
    Write-Warning 'Unsigned build: this installer cannot complete. To try the build, run scripts\dev-register.ps1'
}
