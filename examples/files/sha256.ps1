# Prints the SHA-256 hash of each selected file.

if ($args.Count -eq 0) {
    Write-Host 'Select one or more files first, then run this from their context menu.'
}

foreach ($path in $args) {
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
        Write-Host "$hash  $path"
    }
    else {
        Write-Host "(not a file)  $path"
    }
}

Write-Host ''
Read-Host 'Press Enter to close'
