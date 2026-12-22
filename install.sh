#!/usr/bin/env bash
# Sets up qw-bridge for your user. Run it again after a git pull to update.
set -euo pipefail
cd "$(dirname "$0")"

bin=$HOME/.local/bin
conf=${XDG_CONFIG_HOME:-$HOME/.config}
hypr=$conf/hypr
bridge='python3 [^ ]*qw-bridge'
relogin=

say() { printf '==> %s\n' "$*"; }
die() { printf 'install.sh: %s\n' "$*" >&2; exit 1; }

[ -x /usr/bin/claude-desktop ] || die "Claude Desktop isn't installed (no /usr/bin/claude-desktop)"
[ -f "$hypr/hyprland.lua" ] || die "no $hypr/hyprland.lua, qw-bridge needs Hyprland's Lua config"
python3 -c 'import sys; sys.exit(sys.version_info < (3, 11))' || die "qw-bridge needs Python 3.11 or newer"

missing=()
python3 -c 'import Xlib' 2>/dev/null || missing+=(python-xlib)
command -v ydotool >/dev/null || missing+=(ydotool)
command -v wl-copy >/dev/null || missing+=(wl-clipboard)
if [ ${#missing[@]} -gt 0 ]; then
    command -v pacman >/dev/null || die "install these first: ${missing[*]}"
    say "installing ${missing[*]}"
    sudo pacman -S --needed "${missing[@]}"
fi

if [[ " $(id -nG "$(id -un)") " != *" input "* ]]; then
    say "adding you to the input group, so the bridge can read the keyboard and reach ydotoold"
    sudo usermod -aG input "$(id -un)"
fi
[[ " $(id -nG) " == *" input "* ]] || relogin=1

if [ -n "$relogin" ]; then
    systemctl --user --quiet enable ydotool
else
    systemctl --user --quiet enable --now ydotool
fi || die "couldn't enable ydotoold, start it yourself so it listens on \$XDG_RUNTIME_DIR/.ydotool_socket"

if [ -e "$bin/claude-desktop" ] && ! grep -q 'ozone-platform=x11' "$bin/claude-desktop"; then
    die "$bin/claude-desktop exists and isn't this project's wrapper, move it out of the way and run this again"
fi
install -Dm755 qw-bridge "$bin/qw-bridge"
install -Dm755 claude-desktop-x11 "$bin/claude-desktop"
[ -e "$conf/qw-bridge/config.toml" ] || install -Dm644 config.example.toml "$conf/qw-bridge/config.toml"
say "installed qw-bridge and the claude-desktop wrapper in $bin"

if [ -e "$hypr/qw-bridge.lua" ] || ! grep -RqsI --include='*.lua' qw-proxy "$hypr"; then
    install -m644 hyprland.lua "$hypr/qw-bridge.lua"
    grep -qF qw-bridge.lua "$hypr/hyprland.lua" || printf '\ndofile("%s")\n' "$hypr/qw-bridge.lua" >>"$hypr/hyprland.lua"
    say "hooked $hypr/qw-bridge.lua into your Hyprland config"
else
    say "your Hyprland config already sets qw-bridge up, leaving it alone"
fi

[ "$(command -v claude-desktop)" = "$bin/claude-desktop" ] ||
    say "WARNING: $bin has to come before /usr/bin in PATH, or Claude Desktop won't start through the wrapper and Hyprland won't find qw-bridge"

if [ -z "$relogin" ] && [ -n "${HYPRLAND_INSTANCE_SIGNATURE:-}" ] && [ -n "${DISPLAY:-}" ]; then
    pkill -f "$bridge" && sleep 0.5 || true
    # started by Hyprland like at login, so it doesn't die with whatever terminal or tool ran this script
    hyprctl eval "hl.exec_cmd([[$bin/qw-bridge 2>\"\$XDG_RUNTIME_DIR/qw-bridge.log\"]])" >/dev/null
    sleep 2
    if ! pgrep -f "$bridge" >/dev/null; then
        tail -n 5 "$XDG_RUNTIME_DIR/qw-bridge.log" >&2
        die "qw-bridge didn't start, the lines above are the end of its log"
    fi
    say "qw-bridge is running and logs to \$XDG_RUNTIME_DIR/qw-bridge.log"
fi

echo
echo "Left for you:"
n=1
[ -z "$relogin" ] || echo "  $((n++)). Log out and back in, since you were just added to the input group. The bridge starts with Hyprland."
if pgrep -x claude-desktop >/dev/null && ! pgrep -f 'claude-desktop.*--ozone-platform=x11' >/dev/null; then
    echo "  $((n++)). Quit Claude Desktop completely and open it again, so it starts through the wrapper."
fi
echo "  $((n++)). In Claude Desktop, Settings > Desktop app: turn on Quick write > Dictate anywhere and set its Dictate key to right ctrl (or whatever 'sends' is in $conf/qw-bridge/config.toml)."
echo
echo "Then hold your trigger key (right shift by default) in any app and talk."
