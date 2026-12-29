#!/bin/sh
# Lints, unit tests, and headless Phosh screenshots (in target/look). Independent parts run side by side.
set -eu
cd "$(dirname "$0")"
logs=target/test-logs
rm -rf "$logs"; mkdir -p "$logs"

# Runs a named part in the background, with its own log
names=""
begin() {
  name=$1; shift
  names="$names $name"
  ( "$@" > "$logs/$name.log" 2>&1 && echo ok > "$logs/$name.ok" ) &
}
# Waits for the parts begun so far, and stops unless they all passed
finish() {
  wait
  failed=""
  for name in $names; do
    if [ -e "$logs/$name.ok" ]; then
      echo "$name: passed"
    else
      failed="$failed $name"
      echo "$name: FAILED"; cat "$logs/$name.log"
    fi
  done
  names=""
  [ -z "$failed" ] || exit 1
}

metadata() {
  docker run --rm -v "$PWD/pkg:/pkg:ro" vane-build sh -c \
    "appstreamcli validate --no-net /pkg/*.metainfo.xml && desktop-file-validate /pkg/*.desktop"
}

look() { # compositor settings, then what to run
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
timeout 400 dbus-run-session -- phoc -C /test/$0 -E "sh -c \"python3 -B /test/run.py $1 > /tmp/out 2>&1\"" >/tmp/phoc.log 2>&1
cat /tmp/out; tail -1 /tmp/out | grep -qx PASSED' "$1" "$2"
}

sh cargo.sh fmt --all --check
sh cargo.sh fetch --locked # once, so the parts below do not unpack the same crates over each other
begin lint sh cargo.sh clippy --workspace --all-targets --all-features --target-dir target/lint -- -D warnings
begin unit-tests sh cargo.sh test --workspace --release
begin metadata metadata
begin look-build sh cargo.sh build --release -p vane --features look --target-dir target/look-build
finish

rm -rf target/look; mkdir -p target/look
for part in 1 2 3 4; do
  begin "phone-$part" look phoc.ini "$part/4"
done
begin wide look phoc-wide.ini wide
finish
