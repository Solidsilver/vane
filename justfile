# List the commands
default:
    @just --list

# Build for an Alpine-based phone, in Docker
build:
    sh build.sh

# Install the build on a phone over SSH, such as: just install user@phone
install phone: build
    sh install.sh {{ phone }}

# Run the linters, tests, and screenshots, in Docker
test:
    sh test.sh

# Build a release package, then install and run it in a clean Alpine
package:
    sh package.sh
    sh test/package.sh dist/vane-$(docker run --rm vane-build uname -m).tar.gz

# Rewrite THIRD_PARTY_LICENSES.txt, after changing dependencies
licenses:
    sh cargo.sh fetch --locked
    docker run --rm -v vane-cargo:/root/.cargo/registry -v "$PWD:/src" -w /src vane-build python3 tools/licenses.py

# Download the map data and rebuild the bundled base map
basemap:
    #!/bin/sh
    set -eu
    dir=target/basemap
    mkdir -p "$dir"
    get() { # folder, then address
      [ -d "$dir/$1" ] && return
      curl -fsSL --retry 3 -o "$dir/$1.zip" "$2"
      unzip -qo "$dir/$1.zip" -d "$dir/$1.part"
      mv "$dir/$1.part" "$dir/$1"
    }
    earth=https://naturalearth.s3.amazonaws.com
    for name in land lakes lakes_north_america coastline rivers_lake_centerlines; do
      get "ne_10m_$name" "$earth/10m_physical/ne_10m_$name.zip"
    done
    for name in land lakes coastline; do
      get "ne_50m_$name" "$earth/50m_physical/ne_50m_$name.zip"
    done
    for name in admin_0_boundary_lines_land admin_1_states_provinces_lines roads_north_america; do
      get "ne_10m_$name" "$earth/10m_cultural/ne_10m_$name.zip"
    done
    get county https://www2.census.gov/geo/tiger/GENZ2023/shp/cb_2023_us_county_5m.zip
    get cities https://download.geonames.org/export/dump/cities5000.zip
    [ -x "$dir/venv/bin/python" ] || python3 -m venv "$dir/venv"
    "$dir/venv/bin/pip" install -q shapely pyshp
    "$dir/venv/bin/python" tools/build_basemap.py "$dir"
