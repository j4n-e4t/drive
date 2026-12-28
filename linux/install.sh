#!/bin/sh
# Installs Drive for this user, from a release or from the source code.
# Usage: install.sh [--prefix DIRECTORY] [--uninstall]
# The app itself calls: install.sh --update PREFIX
set -eu
prefix=$HOME/.local
action=install
while [ $# -gt 0 ]; do
    case $1 in
        --prefix|--update)
            [ $# -gt 1 ] || { echo "$1 needs a directory" >&2; exit 1; }
            [ "$1" = --prefix ] || action=update
            prefix=$2; shift 2 ;;
        --uninstall) action=uninstall; shift ;;
        *) sed -n '2,3s/^# //p' "$0"; exit 1 ;;
    esac
done
case $prefix in /*) ;; *) prefix=$PWD/$prefix ;; esac
# The desktop files would need several kinds of escapes for these.
case $prefix in *[!A-Za-z0-9/._+@-]*) echo "Please choose a prefix without spaces and special characters: $prefix" >&2; exit 1 ;; esac
source=$(cd "$(dirname "$0")" && pwd)
app=com.julianeckert.drive
data=$prefix/share
icons=$data/icons/hicolor
symbols="books briefcase building cloud-slash cloud cloud-warning graduation"

service() { command -v systemctl >/dev/null && systemctl --user "$@" 2>/dev/null; }

refresh() {
    if command -v update-desktop-database >/dev/null; then update-desktop-database -q "$data/applications" 2>/dev/null || true; fi
    # The desktop looks at the time of the directory to notice new icons.
    touch "$icons" 2>/dev/null || true
    if [ -f "$icons/icon-theme.cache" ] && command -v gtk-update-icon-cache >/dev/null; then
        gtk-update-icon-cache -q -t -f "$icons" 2>/dev/null || true
    fi
}

if [ $action = uninstall ]; then
    service disable --now drive.service || true
    if [ -x "$prefix/bin/drivectl" ]; then "$prefix/bin/drivectl" quit >/dev/null 2>&1 || true; fi
    for name in $symbols; do rm -f "${icons:?}/scalable/actions/drive-${name:?}-symbolic.svg"; done
    rm -f "${prefix:?}/bin/drive" "${prefix:?}/bin/drivectl"
    rm -f "${data:?}/drive/install.sh" "${data:?}/applications/${app:?}.desktop" "${icons:?}/scalable/apps/${app:?}.svg"
    rm -f "${data:?}/systemd/user/drive.service" "${data:?}/nautilus-python/extensions/drive-nautilus.py" "${data:?}/kio/servicemenus/drive-dolphin.desktop"
    rm -f "${XDG_CONFIG_HOME:-${HOME:?}/.config}/autostart/${app:?}.desktop"
    rmdir "${data:?}/drive" 2>/dev/null || true
    service daemon-reload || true
    refresh
    echo "Drive is removed. Its accounts and downloaded files are still in ${XDG_DATA_HOME:-$HOME/.local/share}/drive."
    echo "To forget an account, use Remove in the app before you uninstall."
    exit
fi

binaries=$source/bin
symbolic=$source/icons
if [ -f "$source/Cargo.toml" ]; then
    command -v cargo >/dev/null || { echo "Rust is missing. See https://rustup.rs" >&2; exit 1; }
    (cd "$source" && cargo build --release --locked)
    binaries=${CARGO_TARGET_DIR:-$source/target}/release
    symbolic=$source/app/icons/scalable/actions
fi
missing=$(ldd "$binaries/drive" "$binaries/drivectl" 2>&1 | grep 'not found' | sort -u || true)
if [ -n "$missing" ]; then
    echo "$missing" >&2
    echo "Drive needs GTK 4.14, libadwaita 1.5 and libheif 1.17 or later, and the system must not be older than the one that built this release." >&2
    exit 1
fi

# Writes a new file and moves it into place: the old version may be running.
put() { # mode, source, destination
    mkdir -p "$(dirname "$3")"
    sed "s|@BIN@|$prefix/bin|g" "$2" > "$3.new"
    chmod "$1" "$3.new"
    mv -f "$3.new" "$3"
}
mkdir -p "$prefix/bin"
for name in drivectl drive; do
    cp "$binaries/$name" "$prefix/bin/$name.new"
    chmod 755 "$prefix/bin/$name.new"
done
put 755 "$source/install.sh" "$data/drive/install.sh"
put 644 "$source/data/$app.desktop" "$data/applications/$app.desktop"
put 644 "$source/data/icons/scalable/apps/$app.svg" "$icons/scalable/apps/$app.svg"
for name in $symbols; do put 644 "$symbolic/drive-$name-symbolic.svg" "$icons/scalable/actions/drive-$name-symbolic.svg"; done
put 644 "$source/data/drive.service" "$data/systemd/user/drive.service"
put 644 "$source/data/drive-nautilus.py" "$data/nautilus-python/extensions/drive-nautilus.py"
# KDE ignores menus that are not executable.
put 755 "$source/data/drive-dolphin.desktop" "$data/kio/servicemenus/drive-dolphin.desktop"
for name in drivectl drive; do mv -f "$prefix/bin/$name.new" "$prefix/bin/$name"; done
refresh
service daemon-reload || true
[ $action = install ] || exit 0

if ! command -v fusermount3 >/dev/null; then echo "Please also install FUSE (the package is called fuse3). Drive cannot show files without it."; fi
service enable drive.service || true
echo "Drive is installed in $prefix. Open it from your applications or run: $prefix/bin/drive"
if "$prefix/bin/drivectl" status >/dev/null 2>&1; then
    echo "An earlier version is running. To change to this one, quit Drive, run '$prefix/bin/drivectl quit' and open it again."
fi
