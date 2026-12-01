#!/bin/sh
# Удаление rb-tui из GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/uninstall.sh | sh
#
# Переменные:
#   RB_TUI_INSTALL_DIR   где лежит бинарник (по умолч. ~/.local/bin)
#   RB_TUI_KEEP_CACHE    =1 - сохранить метрики и ключ
#   RB_TUI_RESTORE_CONFIG =1 - вернуть конфиг OpenCode из бэкапа
set -eu

INSTALL_DIR="${RB_TUI_INSTALL_DIR:-${PREFIX:-$HOME/.local}/bin}"
CACHE_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/reformboss-tui"

say() { printf '%s\n' "$*"; }

if [ -x "$INSTALL_DIR/rb-tui" ]; then
    say "==> очищаю данные rb-tui"
    if [ "${RB_TUI_KEEP_CACHE:-}" = "1" ]; then
        "$INSTALL_DIR/rb-tui" --uninstall --yes --keep-cache || true
    elif [ "${RB_TUI_RESTORE_CONFIG:-}" = "1" ]; then
        "$INSTALL_DIR/rb-tui" --uninstall --yes --restore-config || true
    else
        "$INSTALL_DIR/rb-tui" --uninstall --yes || true
    fi
else
    say "==> бинарник не найден: $INSTALL_DIR/rb-tui"
    say "    чищу только каталог кеша"
fi

if [ "${RB_TUI_KEEP_CACHE:-}" != "1" ] && [ -d "$CACHE_DIR" ]; then
    rm -rf "$CACHE_DIR"
fi

if [ -f "$INSTALL_DIR/rb-tui" ]; then
    rm -f "$INSTALL_DIR/rb-tui"
fi

say "==> убрано: $INSTALL_DIR/rb-tui"
say "    если каталог был в PATH только ради rb-tui, удали строку в ~/.bashrc или ~/.zshrc"
say "    бэкапы конфигов *.bak-* рядом с opencode.json оставлены намеренно"