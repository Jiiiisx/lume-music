param(
    [switch]$CreateShortcut,
    [switch]$NoPause,
    [switch]$ForceDownload
)

$ErrorActionPreference = "Stop"

$SourceUrl = "https://github.com/Jiiiisx/lume-music/releases/download/altstore-source/altstore-source.json"
$DownloadsDir = Join-Path $env:USERPROFILE "Downloads"

if ($CreateShortcut) {
    $desktopDir = [Environment]::GetFolderPath("Desktop")
    $shortcutPath = Join-Path $desktopDir "Update Lume iPhone (USB).lnk"
    $scriptPath = (Resolve-Path $PSCommandPath).Path
    $icoPath = Join-Path $env:LOCALAPPDATA "Programs\LumeMusic\lume-music.ico"

    $wsh = New-Object -ComObject WScript.Shell
    $sc = $wsh.CreateShortcut($shortcutPath)
    $sc.TargetPath = "powershell.exe"
    $sc.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$scriptPath`""
    $sc.WorkingDirectory = (Split-Path $scriptPath -Parent)
    if (Test-Path $icoPath) {
        $sc.IconLocation = "$icoPath,0"
    }
    $sc.Description = "Download latest Lume Music iOS .ipa and launch AltServer for USB sideload"
    $sc.Save()
    Write-Host "Shortcut 1-klik dibuat: $shortcutPath" -ForegroundColor Green
}

Write-Host ""
Write-Host "=== Lume Music iOS USB Updater ===" -ForegroundColor Cyan
Write-Host "Mengecek versi iOS terbaru dari GitHub Releases..." -ForegroundColor Gray

$feed = Invoke-RestMethod -Uri $SourceUrl -TimeoutSec 20
$app = $feed.apps | Where-Object { $_.bundleIdentifier -eq "com.lumemusic.ios" } | Select-Object -First 1
if (-not $app -or -not $app.versions -or $app.versions.Count -eq 0) {
    throw "Data rilis Lume Music iOS tidak ditemukan di feed."
}

$latest = $app.versions[0]
$version = $latest.version
$downloadUrl = $latest.downloadURL
$expectedSize = [int64]$latest.size
$notes = $latest.localizedDescription

New-Item -ItemType Directory -Force -Path $DownloadsDir | Out-Null
$ipaPath = Join-Path $DownloadsDir "LumeMusic-v$version.ipa"

Write-Host "Versi terbaru : v$version ($([Math]::Round($expectedSize / 1MB, 2)) MB)" -ForegroundColor Green
if ($notes) {
    Write-Host "Perubahan     : $notes" -ForegroundColor White
}

$needDownload = $ForceDownload -or (-not (Test-Path $ipaPath))
if (-not $needDownload -and $expectedSize -gt 0) {
    $existingSize = (Get-Item $ipaPath).Length
    if ($existingSize -ne $expectedSize) {
        $needDownload = $true
    }
}

if ($needDownload) {
    Write-Host "Mengunduh $ipaPath ..." -ForegroundColor Yellow
    $tmpPath = "$ipaPath.downloading"
    if (Test-Path $tmpPath) { Remove-Item $tmpPath -Force -ErrorAction SilentlyContinue }
    Invoke-WebRequest -Uri $downloadUrl -OutFile $tmpPath -UseBasicParsing
    Move-Item -Path $tmpPath -Destination $ipaPath -Force
    Write-Host "Download selesai!" -ForegroundColor Green
} else {
    Write-Host "File .ipa v$version sudah ada di lokal (skip download)." -ForegroundColor Green
}

# Copy exact .ipa path to clipboard so user can just Ctrl+V + Enter in AltServer's file dialog.
try {
    Set-Clipboard -Value $ipaPath
    Write-Host "Path .ipa sudah disalin ke Clipboard (tinggal Ctrl+V di dialog file AltServer)." -ForegroundColor Cyan
} catch {}

# Launch AltServer if not already running.
$altServerCandidates = @(
    "${env:ProgramFiles(x86)}\AltServer\AltServer.exe",
    "$env:ProgramFiles\AltServer\AltServer.exe",
    "$env:LOCALAPPDATA\Programs\AltServer\AltServer.exe"
)
$altServerExe = $altServerCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1

if ($altServerExe) {
    $running = Get-Process -Name "AltServer" -ErrorAction SilentlyContinue
    if (-not $running) {
        Write-Host "Menjalankan AltServer..." -ForegroundColor Cyan
        Start-Process -FilePath $altServerExe
        Start-Sleep -Milliseconds 1200
    } else {
        Write-Host "AltServer sudah aktif di system tray." -ForegroundColor Green
    }
} else {
    Write-Host "PERINGATAN: AltServer.exe tidak ditemukan di lokasi standar." -ForegroundColor Yellow
}

# Reveal the downloaded .ipa in Explorer for quick access.
Start-Process -FilePath "explorer.exe" -ArgumentList "/select,`"$ipaPath`""

Write-Host ""
Write-Host "Langkah pasang via kabel USB (tanpa Wi-Fi di iPhone):" -ForegroundColor Yellow
Write-Host "  1. Pastikan iPhone tercolok kabel USB & sudah Trust PC ini."
Write-Host "  2. Tahan tombol [Shift] lalu klik ikon AltServer di pojok kanan bawah taskbar."
Write-Host "  3. Pilih 'Sideload .ipa' -> pilih iPhone kamu -> tekan [Ctrl+V] lalu [Enter]."
Write-Host "  4. PENTING: Jangan uninstall Lume Music di iPhone dulu agar 423 lagu offline aman." -ForegroundColor Cyan
Write-Host ""

if (-not $NoPause) {
    Read-Host "Tekan Enter untuk menutup jendela ini"
}
