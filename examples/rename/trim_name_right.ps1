# Removes a number of characters from the end of names. The extension of a file is kept
# (report_v2.txt, 3 -> report.txt). A name that is not longer than that number is left as it is.
#
#   With a selection  : renames the selected files / folders
#   On the background : renames everything in the folder

$answer = Read-Host 'Number of characters to remove from the end (not counting the extension)'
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
    $item = Get-Item -LiteralPath $path -Force
    if ($item.PSIsContainer) {
        # A folder name may contain dots, but it has no extension
        $base = $item.Name
        $extension = ''
    }
    else {
        $base = [System.IO.Path]::GetFileNameWithoutExtension($item.Name)
        $extension = $item.Extension
    }
    if ($count -eq 0 -or $base.Length -le $count) { continue }
    Rename-Item -LiteralPath $path -NewName ($base.Substring(0, $base.Length - $count) + $extension)
}

# The window closes when the script ends. Keep it open if something went wrong.
if ($Error.Count -gt 0) { Read-Host 'Press Enter to close' }
