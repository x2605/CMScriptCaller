# Removes a number of characters from the start of names (IMG_0001.jpg, 4 -> 0001.jpg).
# A name that is not longer than that number is left as it is.
#
#   With a selection  : renames the selected files / folders
#   On the background : renames everything in the folder

$answer = Read-Host 'Number of characters to remove from the start'
if ($answer -notmatch '^\d+$') {
    Write-Host 'Please enter a number.'
    Read-Host 'Press Enter to close'
    exit
}
$count = [int]$answer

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
    if ($count -eq 0 -or $name.Length -le $count) { continue }
    Rename-Item -LiteralPath $path -NewName $name.Substring($count)
}

# The window closes when the script ends. Keep it open if something went wrong.
if ($Error.Count -gt 0) { Read-Host 'Press Enter to close' }
