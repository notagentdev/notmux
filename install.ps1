# NotMux Windows Installer
# Usage: irm https://raw.githubusercontent.com/notagentdev/notmux/main/install.ps1 | iex
# Or: .\install.ps1 [-Version "0.1.0"]

param(
    [string]$Version
)

$ErrorActionPreference = "Stop"

$Repo = "notagentdev/notmux"
$InstallDir = "$env:LOCALAPPDATA\Programs\NotMux"
# The desktop app and the CLI (TUI, session server) beside it.
$BinName = "notmux-app.exe"
$CliName = "notmux.exe"

# Get version
if (-not $Version) {
    Write-Host "Fetching latest version..."
    try {
        $release = Invoke-RestMethod "https://api.github.com/repos/$Repo/releases/latest"
        $Version = $release.tag_name -replace '^v', ''
    } catch {
        Write-Error "Failed to fetch latest version. Specify version with -Version parameter."
        exit 1
    }
}

$Version = $Version -replace '^v', ''
if ($Version -notmatch '^\d+\.\d+\.\d+$') {
    throw "Invalid release version: $Version"
}

Write-Host "Installing NotMux v$Version..."

# Download
$Artifact = "notmux-windows-x64"
$DownloadUrl = "https://github.com/$Repo/releases/download/v$Version/$Artifact.zip"
$TempDir = New-TemporaryFile | ForEach-Object { Remove-Item $_; New-Item -ItemType Directory -Path $_ }
$ZipPath = Join-Path $TempDir "notmux.zip"

Write-Host "Downloading from $DownloadUrl..."
Invoke-WebRequest -Uri $DownloadUrl -OutFile $ZipPath -UseBasicParsing

# Verify before extracting or touching an existing installation.
$ChecksumPath = Join-Path $TempDir "SHA256SUMS"
Invoke-WebRequest -Uri "https://github.com/$Repo/releases/download/v$Version/SHA256SUMS" -OutFile $ChecksumPath -UseBasicParsing
$Checksums = Get-Content -LiteralPath $ChecksumPath -Raw -Encoding UTF8
$ChecksumLines = @($Checksums -split "`n" | Where-Object {
    $_ -match ('^[a-fA-F0-9]{64}\s+' + [regex]::Escape("$Artifact.zip") + '\s*$')
})
if ($ChecksumLines.Count -ne 1) {
    throw "Missing or ambiguous checksum for $Artifact.zip"
}
$ExpectedHash = ($ChecksumLines[0] -split '\s+')[0]
if ((Get-FileHash -Path $ZipPath -Algorithm SHA256).Hash -ne $ExpectedHash) {
    Remove-Item -Recurse -Force $TempDir
    throw "Checksum verification failed. Installation aborted."
}

# Extract
Write-Host "Extracting..."
Expand-Archive -Path $ZipPath -DestinationPath $TempDir -Force

# Find the extracted executables (may be in a subdirectory)
$ExePath = Get-ChildItem -Path $TempDir -Recurse -Filter $BinName | Select-Object -First 1
$CliPath = Get-ChildItem -Path $TempDir -Recurse -Filter $CliName | Select-Object -First 1
if (-not $ExePath -or -not $CliPath) {
    Write-Error "Could not find $BinName and $CliName in extracted archive."
    exit 1
}

# Install
Write-Host "Installing to $InstallDir..."
if (Test-Path $InstallDir) {
    Remove-Item -Recurse -Force $InstallDir
}
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
Copy-Item -Path $ExePath.FullName -Destination $InstallDir
Copy-Item -Path $CliPath.FullName -Destination $InstallDir

# Add to PATH (user scope)
$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($UserPath -notlike "*$InstallDir*") {
    Write-Host "Adding to PATH..."
    [Environment]::SetEnvironmentVariable("Path", "$UserPath;$InstallDir", "User")
    $env:Path = "$env:Path;$InstallDir"
}

# Create Start Menu shortcut
$StartMenuDir = "$env:APPDATA\Microsoft\Windows\Start Menu\Programs"
$ShortcutPath = Join-Path $StartMenuDir "NotMux.lnk"

Write-Host "Creating Start Menu shortcut..."
$WshShell = New-Object -ComObject WScript.Shell
$Shortcut = $WshShell.CreateShortcut($ShortcutPath)
$Shortcut.TargetPath = Join-Path $InstallDir $BinName
$Shortcut.WorkingDirectory = $InstallDir
$Shortcut.Description = "Terminal multiplexer for managing multiple terminal sessions"
$Shortcut.Save()

# Cleanup
Remove-Item -Recurse -Force $TempDir

Write-Host ""
Write-Host "NotMux installed successfully!" -ForegroundColor Green
Write-Host ""
Write-Host "  TUI:      $InstallDir\$CliName"
Write-Host "  Desktop:  $InstallDir\$BinName"
Write-Host "  Shortcut: $ShortcutPath"
Write-Host ""
Write-Host "Run the TUI with: notmux"
Write-Host "Launch the desktop app from the Start Menu or with: notmux-app"
Write-Host ""
Write-Host "Note: You may need to restart your terminal for PATH changes to take effect."
