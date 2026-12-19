# Copies files out of a folder structure into one flat folder, leaving out what .gitignore
# excludes. Handy for handing a set of source files to a tool that takes no folders.
#
#   With a selection  : collects the selected files, and the files inside the selected folders
#   On the background : collects every file below the folder
#
# The copies go to ___collected___ in the working directory. When a file name occurs more than
# once, the second file goes to ___dup1___, the third to ___dup2___, and so on.

$Top = (Get-Location).Path
$TopPrefix = $Top.TrimEnd('\') + '\'
$MainFolder = '___collected___'

# --- .gitignore support -----------------------------------------------------
# A small subset of the .gitignore rules, read from the .gitignore of the top folder:
#   name      matches a file or folder of that name at any depth
#   name/     the same, but folders only
#   /a/b      (a leading or inner slash) matches only that path below the top folder
#   * ? [ab]  wildcards
# Not supported: ! (negation), **, and .gitignore files in subfolders.

$Rules = @()
function Add-Rule([string]$Line) {
    $pattern = $Line.Trim('/')
    if ($pattern -eq '') { return }
    $script:Rules += [pscustomobject]@{
        Pattern    = $pattern
        FolderOnly = $Line.EndsWith('/')
        Anchored   = $Line.TrimEnd('/').Contains('/')
    }
}

$ignoreFile = Join-Path $Top '.gitignore'
if (Test-Path -LiteralPath $ignoreFile) {
    foreach ($line in Get-Content -LiteralPath $ignoreFile) {
        $line = $line.Trim()
        if ($line -eq '' -or $line.StartsWith('#') -or $line.StartsWith('!')) { continue }
        Add-Rule $line
    }
}

# $Path is relative to the top folder and uses / as its separator.
# A rule that matches a parent folder ignores everything inside it as well.
function Test-Ignored([string]$Path, [bool]$IsFolder) {
    $parts = $Path.Split('/')
    foreach ($rule in $Rules) {
        for ($i = 0; $i -lt $parts.Count; $i++) {
            $isLast = ($i -eq $parts.Count - 1)
            # Every part but the last is a folder; the last one is whatever $Path itself is
            if ($rule.FolderOnly -and $isLast -and -not $IsFolder) { continue }
            if ($rule.Anchored) {
                $candidate = $parts[0..$i] -join '/'
            }
            else {
                $candidate = $parts[$i]
            }
            if ($candidate -like $rule.Pattern) { return $true }
        }
    }
    return $false
}
# ----------------------------------------------------------------------------

# Never collect repository data, nor the output of an earlier run
Add-Rule '.git/'
Add-Rule "/$MainFolder/"
Add-Rule '/___dup*___/'

function Get-RelativePath([string]$FullName) {
    if ($FullName.StartsWith($TopPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        return $FullName.Substring($TopPrefix.Length).Replace('\', '/')
    }
    return [System.IO.Path]::GetFileName($FullName)
}

# 1. What to search
if ($args.Count -gt 0) {
    $roots = $args
}
else {
    $roots = @($Top)
}

# 2. Every file below it
$sources = @()
foreach ($root in $roots) {
    if (-not (Test-Path -LiteralPath $root)) {
        Write-Host "Not found: $root"
        continue
    }
    $item = Get-Item -LiteralPath $root -Force
    if ($item.PSIsContainer) {
        $sources += @(Get-ChildItem -LiteralPath $item.FullName -File -Recurse -Force -ErrorAction SilentlyContinue)
    }
    else {
        $sources += $item
    }
}

# 3. Copy, putting a repeated name into the first folder where it is still free
$copied = 0
$skipped = 0
foreach ($file in $sources) {
    $relative = Get-RelativePath $file.FullName
    if (Test-Ignored $relative $false) {
        $skipped++
        continue
    }

    $number = 0
    $folder = Join-Path $Top $MainFolder
    while (Test-Path -LiteralPath (Join-Path $folder $file.Name)) {
        $number++
        $folder = Join-Path $Top "___dup${number}___"
    }

    try {
        [System.IO.Directory]::CreateDirectory($folder) | Out-Null
        [System.IO.File]::Copy($file.FullName, (Join-Path $folder $file.Name))
        $copied++
        Write-Host "$(Split-Path -Leaf $folder)  <-  $relative"
    }
    catch {
        Write-Host "FAILED  $relative : $($_.Exception.Message)"
    }
}

Write-Host ''
Write-Host "Copied $copied file(s), skipped $skipped ignored file(s)."
Read-Host 'Press Enter to close'
