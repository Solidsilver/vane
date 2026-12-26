#!/bin/sh
# Copies the built app and user alert timer to the phone, for its user only. No root needed.
# install.sh [address]
set -euo pipefail
cd "$(dirname "$0")"
COPYFILE_DISABLE=1 tar --no-xattrs -cf - -C target/phone/release linux-weather -C ../../../pkg . |
ssh -o ConnectTimeout=10 -o BatchMode=yes -o HostKeyAlias=wilson "user@${1:-wilson}" 'set -eu
bin=$HOME/.local/bin
share=$HOME/.local/share
systemd=$HOME/.config/systemd/user
mkdir -p "$bin" "$share/applications" "$share/icons/hicolor/scalable/apps" "$share/linux-weather/fonts" "$systemd"
stage=$(mktemp -d "$bin/.weather.XXXXXX")
trap "rm -rf \"$stage\"" EXIT
tar -C "$stage" -xf -
cd "$stage"
chmod 755 linux-weather
ldd linux-weather >/dev/null
sed -i "s|^Exec=.*|Exec=$bin/linux-weather|" mobi.wilson.Weather.desktop
mv mobi.wilson.Weather.svg "$share/icons/hicolor/scalable/apps/"
mv fonts/* "$share/linux-weather/fonts/"
mv mobi.wilson.Weather.desktop "$share/applications/"
mv linux-weather-alerts.service linux-weather-alerts.timer "$systemd/"
mv linux-weather "$bin/"
touch "$share/icons/hicolor"
if command -v systemctl >/dev/null 2>&1; then
  if systemctl --user daemon-reload && systemctl --user enable --now linux-weather-alerts.timer; then
    echo "Background alert timer active: $(systemctl --user is-active linux-weather-alerts.timer)"
  else
    echo "WARNING: could not enable linux-weather-alerts.timer (no user systemd session?). Alerts will not run in the background." >&2
  fi
else
  echo "WARNING: systemctl not found on target; background alert timer was not enabled." >&2
fi'
