# Adds a suffix to names. For a file the suffix goes in front of the extension
# (photo.jpg -> photo_old.jpg); for a folder it goes at the end of the name.
#
#   With a selection  : renames the selected files / folders
#   On the background : renames everything in the folder

$suffix = Read-Host 'Suffix to add'
if ($suffix -eq '') { exit }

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
    $item = Get-Item -LiteralPath $path -Force
    if ($item.PSIsContainer) {
        # A folder name may contain dots, but it has no extension
        $newName = $item.Name + $suffix
    }
    else {
        $newName = [System.IO.Path]::GetFileNameWithoutExtension($item.Name) + $suffix + $item.Extension
    }
    Rename-Item -LiteralPath $path -NewName $newName
}

# The window closes when the script ends. Keep it open if something went wrong.
if ($Error.Count -gt 0) { Read-Host 'Press Enter to close' }
