# Shows what a script receives from CMScriptCaller. A good starting point for your own scripts.
#
#   Right-click on selected files / folders:
#       $args              = the full paths of everything that is selected
#       working directory  = the folder that contains the first selected item
#
#   Right-click on the empty area of a folder:
#       $args              = empty
#       working directory  = that folder
#
# The console window closes as soon as the script ends, so pause at the end whenever there is
# output worth reading.

Write-Host "Working directory : $(Get-Location)"
Write-Host "Number of items   : $($args.Count)"
Write-Host ''

if ($args.Count -eq 0) {
    Write-Host 'Nothing was passed, so this was a right-click on the folder background.'
    Write-Host 'A script usually works on the whole folder in that case:'
    Write-Host ''
    Get-ChildItem | ForEach-Object { Write-Host "    $($_.Name)" }
}

foreach ($path in $args) {
    # Use -LiteralPath for paths you were given: with -Path, the characters [ ] * ? in a file
    # name would be read as a wildcard pattern.
    if (Test-Path -LiteralPath $path -PathType Container) {
        Write-Host "folder  $path"
    }
    elseif (Test-Path -LiteralPath $path) {
        $extension = [System.IO.Path]::GetExtension($path).ToLower()
        Write-Host "file    $path    (extension: $extension)"
    }
    else {
        Write-Host "gone    $path"
    }
}

Write-Host ''
Read-Host 'Press Enter to close'
