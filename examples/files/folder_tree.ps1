# Writes the folder structure of the working directory to FOLDER_TREE.txt, one path per line,
# leaving out what .gitignore excludes. Handy for describing a project layout to someone else.
#
# Works on the whole folder that was right-clicked (or that contains the selection); the
# selection itself is not used.

$Top = (Get-Location).Path
$OutputName = 'FOLDER_TREE.txt'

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

# The repository data itself is never part of the listing
Add-Rule '.git/'

# Lists $Folder: its files first, then each subfolder followed by its own content.
function Get-Tree([string]$Folder, [string]$Prefix) {
    $items = @(Get-ChildItem -LiteralPath $Folder -Force -ErrorAction SilentlyContinue | Sort-Object Name)

    foreach ($file in $items | Where-Object { -not $_.PSIsContainer }) {
        $relative = $Prefix + $file.Name
        if (-not (Test-Ignored $relative $false)) { $relative }
    }

    # (not named $folder: PowerShell variable names ignore case, so that would overwrite $Folder)
    foreach ($child in $items | Where-Object { $_.PSIsContainer }) {
        $relative = $Prefix + $child.Name
        if (Test-Ignored $relative $true) { continue }
        "$relative/"
        # A junction or symbolic link may point back at one of its parents: list it, stay out of it
        if ($child.Attributes -band [System.IO.FileAttributes]::ReparsePoint) { continue }
        Get-Tree $child.FullName "$relative/"
    }
}

$lines = @(Get-Tree $Top '')
$lines | Out-File -LiteralPath (Join-Path $Top $OutputName) -Encoding UTF8
Write-Host "Wrote $($lines.Count) lines to $OutputName"

# The window closes when the script ends. Keep it open if something went wrong.
if ($Error.Count -gt 0) { Read-Host 'Press Enter to close' }
