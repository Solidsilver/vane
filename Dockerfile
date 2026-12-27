# Everything needed to build and test Vane. cargo.sh builds this image the first time it runs.
FROM docker.io/library/alpine:3.25
RUN apk add --no-cache \
  rust cargo rust-clippy rustfmt cmake pkgconf \
  gtk4.0-dev libadwaita-dev sqlite-dev \
  appstream desktop-file-utils \
  dbus phoc grim python3 adwaita-icon-theme font-droid
