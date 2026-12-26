#!/bin/sh
# Copies the built Vane app and user alert timer to the phone, for its user only. No root needed.
# install.sh [address]
set -euo pipefail
cd "$(dirname "$0")"
COPYFILE_DISABLE=1 tar --no-xattrs -cf - -C target/phone/release vane -C ../../../pkg . |
ssh -o ConnectTimeout=10 -o BatchMode=yes -o HostKeyAlias=wilson "user@${1:-wilson}" 'set -eu
bin=$HOME/.local/bin
share=$HOME/.local/share
systemd=$HOME/.config/systemd/user
mkdir -p "$bin" "$share/applications" "$share/icons/hicolor/scalable/apps" "$share/vane/fonts" "$systemd"
stage=$(mktemp -d "$bin/.vane.XXXXXX")
trap "rm -rf \"$stage\"" EXIT
tar -C "$stage" -xf -
cd "$stage"
chmod 755 vane
ldd vane >/dev/null
sed -i "s|^Exec=.*|Exec=$bin/vane|" mobi.wilson.Vane.desktop
mv mobi.wilson.Vane.svg "$share/icons/hicolor/scalable/apps/"
mv fonts/* "$share/vane/fonts/"
mv mobi.wilson.Vane.desktop "$share/applications/"
mv vane-alerts.service vane-alerts.timer "$systemd/"
mv vane "$bin/"
touch "$share/icons/hicolor"
if command -v systemctl >/dev/null 2>&1; then
  if systemctl --user daemon-reload && systemctl --user enable --now vane-alerts.timer; then
    echo "Background alert timer active: $(systemctl --user is-active vane-alerts.timer)"
  else
    echo "WARNING: could not enable vane-alerts.timer (no user systemd session?). Alerts will not run in the background." >&2
  fi
else
  echo "WARNING: systemctl not found on target; background alert timer was not enabled." >&2
fi'
