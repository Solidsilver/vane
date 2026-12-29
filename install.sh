#!/bin/sh
# Installs the built Vane app and its alert timer for one user. No root needed.
# Everything is checked before anything is replaced, and a failed install puts the old files back.
#   install.sh              on this computer, from a release download or "cargo build --release"
#   install.sh user@phone   on a phone over SSH, from a release download or "sh build.sh"
set -eu
cd "$(dirname "$0")"
if [ -f vane ]; then from=. # a release download has the app beside this script
elif [ $# -gt 0 ]; then from=target/phone/release
else from=target/release
fi
[ -x "$from/vane" ] || { echo "$from/vane is missing. Build it first." >&2; exit 1; }
# Keeps macOS file attributes out of the package. BusyBox tar has no such option, and no need of it.
plain=--no-xattrs
tar $plain -cf /dev/null install.sh 2>/dev/null || plain=
if [ $# -gt 0 ]; then
  to=$1
  run() { ssh -o ConnectTimeout=10 "$to" "$1"; }
else
  run() { sh -c "$1"; }
fi
COPYFILE_DISABLE=1 tar $plain -cf - "$from/vane" pkg |
run "from=$from"'
set -eu
bin=$HOME/.local/bin
share=$HOME/.local/share
systemd=$HOME/.config/systemd/user
mkdir -p "$bin" "$share/applications" "$share/metainfo" "$share/icons/hicolor/scalable/apps" "$share/vane/fonts" "$systemd"
stage=$(mktemp -d "$bin/.vane.XXXXXX")
trap "rm -rf \"$stage\"" EXIT
trap "exit 1" HUP INT TERM
mkdir "$stage/in" "$stage/old"
tar -C "$stage/in" -xf -
mv "$stage/in/pkg" "$stage/new"
mv "$stage/in/$from/vane" "$stage/new/vane"
cd "$stage/new"
chmod 755 vane
sed -i "s|^Exec=.*|Exec=$bin/vane|" io.github.solidsilver.Vane.desktop

# One line per file: where it is staged, then where it goes. The app comes last.
files="io.github.solidsilver.Vane.svg $share/icons/hicolor/scalable/apps/io.github.solidsilver.Vane.svg"
for f in fonts/*; do files="$files
$f $share/vane/$f"; done
files="$files
io.github.solidsilver.Vane.desktop $share/applications/io.github.solidsilver.Vane.desktop
io.github.solidsilver.Vane.metainfo.xml $share/metainfo/io.github.solidsilver.Vane.metainfo.xml
vane-alerts.service $systemd/vane-alerts.service
vane-alerts.timer $systemd/vane-alerts.timer
vane $bin/vane"

echo "$files" | while read -r from to; do
  [ -s "$from" ] || { echo "Missing from the package: $from. Nothing was changed." >&2; exit 1; }
done
libs=$(ldd ./vane 2>&1) || { echo "$libs" >&2; echo "Vane cannot run on this system. Nothing was changed." >&2; exit 1; }
case $libs in
  *"not found"*) echo "$libs" | grep "not found" >&2; echo "Libraries are missing. Nothing was changed." >&2; exit 1;;
esac

restore() {
  echo "Install failed. Putting the previous version back." >&2
  echo "$files" | while read -r from to; do
    if [ -e "$stage/old/$from" ]; then mv -f "$stage/old/$from" "$to"
    elif [ ! -e "$stage/new/$from" ]; then rm -f "$to"
    fi
  done
}
mkdir -p "$stage/old/fonts"
echo "$files" | while read -r from to; do
  if [ -e "$to" ]; then cp -p "$to" "$stage/old/$from"; fi
done
trap "restore; rm -rf \"$stage\"" EXIT
# The stage is in the same home folder, so each move is atomic
echo "$files" | while read -r from to; do mv -f "$from" "$to"; done
trap "rm -rf \"$stage\"" EXIT
touch "$share/icons/hicolor"

if command -v systemctl >/dev/null 2>&1; then
  if systemctl --user daemon-reload && systemctl --user enable --now vane-alerts.timer &&
    systemctl --user is-active --quiet vane-alerts.timer; then
    echo "Vane installed. Background alert timer active."
  else
    echo "WARNING: Vane is installed, but vane-alerts.timer is not running (no user systemd session?). Alerts will not run in the background." >&2
  fi
else
  echo "WARNING: Vane is installed, but systemctl was not found. Alerts will not run in the background." >&2
fi'
