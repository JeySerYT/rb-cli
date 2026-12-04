# Удаление rb-tui на Windows.
#
#   irm https://raw.githubusercontent.com/JeySerYT/rb-cli/main/uninstall.ps1 | iex
#
# Переменные:
#   RB_TUI_INSTALL_DIR     где лежит rb-tui.exe (по умолч. %LOCALAPPDATA%\rb-tui\bin)
#   RB_TUI_KEEP_CACHE      =1 - сохранить метрики и ключ
#   RB_TUI_RESTORE_CONFIG  =1 - вернуть конфиг OpenCode из бэкапа
#
# Сообщения в консоль намеренно на ASCII: Windows PowerShell 5.1 читает
# файл без BOM как ANSI, и кириллица в строковых литералах ломает разбор.
# Комментарии кириллицей безопасны. BOM добавлять нельзя: он ломает `irm | iex`.

$ErrorActionPreference = "Continue"

$installDir = if ($env:RB_TUI_INSTALL_DIR) {
    $env:RB_TUI_INSTALL_DIR
} else {
    Join-Path $env:LOCALAPPDATA "rb-tui\bin"
}
$cacheDir = if ($env:LOCALAPPDATA) {
    Join-Path $env:LOCALAPPDATA "rb-tui"
} else {
    Join-Path $env:USERPROFILE "AppData\Local\rb-tui"
}
$exe = Join-Path $installDir "rb-tui.exe"

if (Test-Path $exe) {
    Write-Host "==> cleaning rb-tui data"
    $args = @("--uninstall", "--yes")
    if ($env:RB_TUI_KEEP_CACHE -eq "1") { $args += "--keep-cache" }
    if ($env:RB_TUI_RESTORE_CONFIG -eq "1") { $args += "--restore-config" }
    & $exe @args
} else {
    Write-Host "==> binary not found: $exe"
    Write-Host "    cleaning the cache directory only"
}

if ($env:RB_TUI_KEEP_CACHE -ne "1" -and (Test-Path $cacheDir)) {
    Get-ChildItem -Path $cacheDir -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -ne "bin" } |
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}

if (Test-Path $exe) {
    Remove-Item $exe -Force -ErrorAction SilentlyContinue
}
if (Test-Path $installDir) {
    Remove-Item $installDir -Recurse -Force -ErrorAction SilentlyContinue
}
if ((Test-Path $cacheDir) -and -not (Get-ChildItem -Path $cacheDir -Force -ErrorAction SilentlyContinue)) {
    Remove-Item $cacheDir -Recurse -Force -ErrorAction SilentlyContinue
}

# Убрать каталог из пользовательского PATH.
if ([Environment]::OSVersion.Platform -eq "Win32NT") {
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if ($userPath) {
        $parts = $userPath -split ";" | Where-Object {
            $_ -and ($_.TrimEnd([char]"\") -ine $installDir.TrimEnd([char]"\"))
        }
        if ($parts.Count -ne ($userPath -split ";" | Where-Object { $_ }).Count) {
            [Environment]::SetEnvironmentVariable("Path", ($parts -join ";"), "User")
            Write-Host "==> removed from PATH: $installDir"
            Write-Host "    restart the terminal so PATH refreshes"
        }
    }
}

Write-Host "==> rb-tui removed"
Write-Host "    config backups *.bak-* next to opencode.json are kept on purpose"