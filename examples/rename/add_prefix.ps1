# Adds a prefix to names.
#
#   With a selection  : renames the selected files / folders
#   On the background : renames everything in the folder

$prefix = Read-Host 'Prefix to add'
if ($prefix -eq '') { exit }

if ($args.Count -gt 0) {
    $targets = $args
}
else {
    $targets = @(Get-ChildItem | ForEach-Object { $_.FullName })
}

foreach ($path in $targets) {
    if (-not (Test-Path -LiteralPath $path)) {
        Write-Host "Not found: $path"
        continue
    }
    $name = [System.IO.Path]::GetFileName($path)
    Rename-Item -LiteralPath $path -NewName ($prefix + $name)
}

# The window closes when the script ends. Keep it open if something went wrong.
if ($Error.Count -gt 0) { Read-Host 'Press Enter to close' }
