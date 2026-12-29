#!/bin/sh
# Builds Vane and packs it with its installer, as dist/vane-<cpu>.tar.gz. Releases are made of these.
set -eu
cd "$(dirname "$0")"
sh build.sh
docker run --rm ${VANE_PLATFORM:+--platform=$VANE_PLATFORM} -v "$PWD:/src" -w /src vane-build sh -euc '
name=vane-$(uname -m)
mkdir -p dist "/tmp/$name"
cp -R target/phone/release/vane pkg install.sh LICENSE CREDITS.md THIRD_PARTY_LICENSES.txt "/tmp/$name"
chown -R 0:0 "/tmp/$name"
tar -czf "dist/$name.tar.gz" -C /tmp "$name"
echo "dist/$name.tar.gz"'
