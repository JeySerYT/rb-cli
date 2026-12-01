#!/bin/sh
# Установщик rb-tui из GitHub Releases.
#
#   curl -fsSL https://raw.githubusercontent.com/JeySerYT/rb-tui/main/install.sh | sh
#
# Переменные:
#   RB_TUI_REPO          owner/repo (по умолч. JeySerYT/rb-tui)
#   RB_TUI_VERSION       версия без v (по умолч. latest)
#   RB_TUI_INSTALL_DIR   куда ставить бинарник (по умолч. ~/.local/bin)
#   RB_TUI_BASE_URL      свой базовый URL вместо GitHub (для тестов)
set -eu

REPO="${RB_TUI_REPO:-JeySerYT/rb-tui}"
VERSION="${RB_TUI_VERSION:-latest}"
INSTALL_DIR="${RB_TUI_INSTALL_DIR:-${PREFIX:-$HOME/.local}/bin}"

say() { printf '%s\n' "$*"; }
die() { printf 'ошибка: %s\n' "$*" >&2; exit 1; }

if command -v curl >/dev/null 2>&1; then
    download() { curl -fsSL -o "$1" "$2"; }
elif command -v wget >/dev/null 2>&1; then
    download() { wget -q -O "$1" "$2"; }
else
    die "нужен curl или wget"
fi

os="$(uname -s)"
case "$os" in
    Linux) os="linux" ;;
    Darwin) os="darwin" ;;
    *) die "неподдерживаемая ОС: $os (для Windows скачай архив со страницы релизов вручную)" ;;
esac

arch="$(uname -m)"
# Терминал под Rosetta сообщает x86_64, хотя машина на Apple Silicon.
if [ "$os" = "darwin" ] && [ "$arch" = "x86_64" ]; then
    if [ "$(sysctl -in sysctl.proc_translated 2>/dev/null || true)" = "1" ]; then
        arch="arm64"
    fi
fi
case "$arch" in
    x86_64|amd64) arch="x86_64" ;;
    aarch64|arm64) arch="arm64" ;;
    *) die "неподдерживаемая архитектура: $arch" ;;
esac

asset="rb-tui-${os}-${arch}.tar.gz"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT INT TERM

if [ -n "${RB_TUI_BASE_URL:-}" ]; then
    base="$RB_TUI_BASE_URL"
elif [ "$VERSION" = "latest" ]; then
    # У проектов только с бетами нет /releases/latest — берём первый из API.
    if download "$tmp/releases.json" \
        "https://api.github.com/repos/${REPO}/releases?per_page=1"; then
        tag="$(sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' "$tmp/releases.json" | head -1)"
    else
        tag=""
    fi
    [ -n "$tag" ] || die "не удалось определить последний релиз ${REPO}"
    base="https://github.com/${REPO}/releases/download/${tag}"
else
    base="https://github.com/${REPO}/releases/download/v${VERSION}"
fi

say "==> скачиваю $asset"
download "$tmp/$asset" "$base/$asset" \
    || die "не удалось скачать $base/$asset (для этой платформы может не быть сборки)"

# sha256sum есть в Linux и в coreutils на macOS, shasum -a 256 — всегда в macOS.
check_sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        (cd "$1" && sha256sum -c "$2" >/dev/null)
    elif command -v shasum >/dev/null 2>&1; then
        (cd "$1" && shasum -a 256 -c "$2" >/dev/null)
    else
        return 2
    fi
}

if download "$tmp/$asset.sha256" "$base/$asset.sha256" 2>/dev/null; then
    if check_sha256 "$tmp" "$asset.sha256"; then
        say "==> контрольная сумма ok"
    else
        rc=$?
        if [ "$rc" -eq 2 ]; then
            die "нет sha256sum или shasum — проверить целостность нечем"
        fi
        die "контрольная сумма не совпала"
    fi
else
    die "нет файла контрольной суммы $asset.sha256 — установка отменена"
fi

tar -xzf "$tmp/$asset" -C "$tmp" rb-tui || die "архив повреждён"

mkdir -p "$INSTALL_DIR"
if command -v install >/dev/null 2>&1; then
    install -m 755 "$tmp/rb-tui" "$INSTALL_DIR/rb-tui"
else
    cp "$tmp/rb-tui" "$INSTALL_DIR/rb-tui"
    chmod 755 "$INSTALL_DIR/rb-tui"
fi

say "==> установлено: $INSTALL_DIR/rb-tui"
"$INSTALL_DIR/rb-tui" --version

if [ "${RB_TUI_SETUP:-}" = "1" ]; then
    say "==> настройка: ключ и конфиги агентов"
    "$INSTALL_DIR/rb-tui" --setup
else
    say "    дальше: rb-tui --setup   (ключ + конфиги агентов)"
    say "    удалить: rb-tui --uninstall   или uninstall.sh"
fi

case ":${PATH}:" in
    *":$INSTALL_DIR:"*) ;;
    *)
        say "добавь в PATH: export PATH=\"$INSTALL_DIR:\$PATH\""
        if [ "$os" = "darwin" ]; then
            say "  для zsh: echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.zshrc && exec zsh"
        else
            say "  для bash: echo 'export PATH=\"$INSTALL_DIR:\$PATH\"' >> ~/.bashrc"
        fi
        ;;
esac
