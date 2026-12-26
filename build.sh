#!/bin/sh
set -eu
cd "$(dirname "$0")"
sh cargo.sh build --release -p linux-weather
