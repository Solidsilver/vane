#!/bin/sh
# Lints, unit tests, and headless Phosh screenshots (in target/look).
set -eu
cd "$(dirname "$0")"
sh cargo.sh fmt --all --check
sh cargo.sh clippy --workspace --all-targets --all-features -- -D warnings
sh cargo.sh test --workspace --release
docker run --rm -v "$PWD/pkg:/pkg:ro" vane-build sh -c \
  "appstreamcli validate --no-net /pkg/*.metainfo.xml && desktop-file-validate /pkg/*.desktop"
sh cargo.sh build --release -p vane --features look --target-dir target/look-build
rm -rf target/look; mkdir -p target/look
docker run --rm --security-opt seccomp=unconfined \
  -v "$PWD/test:/test:ro" \
  -v "$PWD/pkg/fonts:/fonts:ro" \
  -v "$PWD/target/look:/look" \
  -v "$PWD/target/look-build/release/vane:/tmp/vane:ro" \
  vane-build sh -c '
export XDG_RUNTIME_DIR=/tmp/run HOME=/tmp/home XDG_CONFIG_HOME=/tmp/home/config XDG_DATA_HOME=/tmp/home/data GSETTINGS_BACKEND=keyfile NO_AT_BRIDGE=1
export WLR_BACKENDS=headless WLR_RENDERER=pixman LIBGL_ALWAYS_SOFTWARE=1 GSK_RENDERER=cairo
mkdir -p $HOME/config/gtk-4.0 $HOME/data
printf "[Settings]\ngtk-decoration-layout=:\ngtk-font-name=Adwaita Sans 11\n" > $HOME/config/gtk-4.0/settings.ini
mkdir -p -m 700 $XDG_RUNTIME_DIR
timeout 400 dbus-run-session -- phoc -C /test/phoc.ini -E "sh -c \"python3 -B /test/run.py > /tmp/out 2>&1\"" >/tmp/phoc.log 2>&1
cat /tmp/out; tail -1 /tmp/out | grep -qx PASSED || exit 1
timeout 60 dbus-run-session -- phoc -C /test/phoc-wide.ini -E "sh -c \"python3 -B /test/run.py wide > /tmp/out 2>&1\"" >/tmp/phoc.log 2>&1
cat /tmp/out; tail -1 /tmp/out | grep -qx PASSED'
