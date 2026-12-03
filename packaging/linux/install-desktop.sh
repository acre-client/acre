#!/bin/sh
# Item LNXICON1 (client/docs/LINUX-NOTES.md finding 1): install acre's desktop entry and icon
# for the current user, so Wayland / X11 desktops match the window's app id `acre` to them
# and show acre's icon on the taskbar and the window instead of the generic one.
#
#   sh packaging/linux/install-desktop.sh /path/to/acre
#
# Writes exactly two files and deletes nothing:
#   ~/.local/share/icons/hicolor/256x256/apps/acre.png   (acre_256.png beside this script in the
#       release tarball, else crates/acre/assets/acre_256.png in the source tree)
#   ~/.local/share/applications/acre.desktop              (this folder's template, with
#       Exec= the binary's absolute path and Path= its folder, so the exe-folder rule of
#       item INSTDIR1 finds the DATs when launched from the menu)
# Then refreshes the desktop database and the icon cache, when those tools exist.
set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 /path/to/acre" >&2
    exit 2
fi
bin=$1
if [ ! -f "$bin" ]; then
    echo "install-desktop: not a file: $bin" >&2
    exit 1
fi
bin_dir=$(cd "$(dirname "$bin")" && pwd -P)
bin_abs=$bin_dir/$(basename "$bin")

here=$(cd "$(dirname "$0")" && pwd -P)
client=$(cd "$here/../.." && pwd -P)
template=$here/acre.desktop
icon_src=$here/acre_256.png                       # the release tarball lays the icon beside this script
[ -f "$icon_src" ] || icon_src=$client/crates/acre/assets/acre_256.png   # the source tree (LNXREL1)
for f in "$template" "$icon_src"; do
    if [ ! -f "$f" ]; then
        echo "install-desktop: missing: $f" >&2
        exit 1
    fi
done

data_home=${XDG_DATA_HOME:-$HOME/.local/share}
icon_dir=$data_home/icons/hicolor/256x256/apps
app_dir=$data_home/applications
icon_dst=$icon_dir/acre.png
desktop_dst=$app_dir/acre.desktop

mkdir -p "$icon_dir" "$app_dir"
cp "$icon_src" "$icon_dst"
echo "wrote $icon_dst"

# The template, line by line, with Exec= replaced by the quoted absolute path and Path= added
# after it (no sed: a path's characters never meet a pattern this way).
while IFS= read -r line || [ -n "$line" ]; do
    case $line in
        Exec=*) printf 'Exec="%s"\nPath=%s\n' "$bin_abs" "$bin_dir" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "$template" > "$desktop_dst"
echo "wrote $desktop_dst"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$app_dir" 2>/dev/null || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -q -t "$data_home/icons/hicolor" 2>/dev/null || true
fi
echo "done: launch acre from the menu, or run $bin_abs; the window and taskbar carry the acre icon"
