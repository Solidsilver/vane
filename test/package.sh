#!/bin/sh
# Installs a packed release in a clean Alpine, as an ordinary user, then runs it. Example: sh test/package.sh dist/vane-aarch64.tar.gz
set -eu
docker run --rm -v "$(cd "$(dirname "$1")" && pwd):/dist:ro" docker.io/library/alpine:3.25 sh -euc '
apk add -q libadwaita sqlite-libs >/dev/null
adduser -D user
su user -c "set -eu
cd
tar -xzf /dist/$0
sh ${0%.tar.gz}/install.sh
sh ${0%.tar.gz}/install.sh   # and again, as an upgrade
for f in applications/io.github.solidsilver.Vane.desktop metainfo/io.github.solidsilver.Vane.metainfo.xml vane/fonts/SofiaSansExtraCondensed.ttf; do
  test -s .local/share/\$f
done
.local/bin/vane --check-alerts"
echo "$0 installs and runs"' "$(basename "$1")"
