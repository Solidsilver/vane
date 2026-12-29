<div align="center">

<img src="pkg/io.github.solidsilver.Vane.svg" width="64" height="64" alt="">

# Vane

A weather app for Linux phones and desktops that shows how much the forecast could vary.

[![Release](https://img.shields.io/github/v/release/Solidsilver/vane)](https://github.com/Solidsilver/vane/releases/latest) [![Check](https://img.shields.io/github/actions/workflow/status/Solidsilver/vane/check.yml?branch=main&label=check)](https://github.com/Solidsilver/vane/actions/workflows/check.yml) [![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

[Install](#install) · [Development](#development) · [Data sources](#data-sources) · [Privacy](#privacy) · [AI use](#ai-use) · [Credits](CREDITS.md)

</div>

- Zoom from 6 hours to 10 days on one graph. Tap a time for details.
- Read the shaded band around the temperature line. The wider it gets, the more the forecasts disagree.
- Follow rain, clouds, smoke and wind on the map. The base map works offline.
- Save places worldwide or use your current location. In the US, you can also check radar, nearby weather stations and National Weather Service alerts.

![Vane on a phone showing the forecast, a selected hour, the weather map and an alert with sample data](docs/screenshots.png)

## Install

### postmarketOS and Alpine

The download needs Alpine 3.25 or newer, or a system based on it. On the phone or computer:

```sh
sudo apk add libadwaita sqlite-libs
wget https://github.com/Solidsilver/vane/releases/latest/download/vane-$(uname -m).tar.gz
tar -xzf vane-$(uname -m).tar.gz
sh vane-$(uname -m)/install.sh
```

This installs Vane in `~/.local/bin` and adds it to your app menu. To upgrade, do the same again. SHA-256 checksums are attached to each [release](https://github.com/Solidsilver/vane/releases).

To install on a phone from another computer, download the phone's version there, unpack it, and run `sh install.sh user@phone` in its folder.

### Other systems

Build Vane from source. You’ll need Rust 1.92 or newer, Cargo, a C compiler, CMake, pkg-config, and glib-compile-resources. Install the development files for GTK 4.16+, libadwaita 1.10+, Pango 1.56+ and SQLite.

<details>
<summary><strong>Packages for Alpine, Fedora and Arch</strong></summary>

```sh
# Alpine or postmarketOS
sudo apk add rust cargo cmake pkgconf gtk4.0-dev libadwaita-dev sqlite-dev
# Fedora
sudo dnf install rust cargo cmake gcc gtk4-devel libadwaita-devel sqlite-devel
# Arch
sudo pacman -S rust cmake pkgconf gtk4 libadwaita sqlite
```

</details>

```sh
git clone https://github.com/Solidsilver/vane.git
cd vane
cargo build --release
sh install.sh
```

To try it before installing, run `WEATHER_FONTS=pkg/fonts target/release/vane` after the build.

### Background alerts

The installer tries to enable a systemd user timer that checks for US alerts about every 15 minutes. Without the timer, open Vane to check alerts.

## Development

The [GTK interface](app/src/main.rs) and [weather data and cache](core/src/lib.rs) are written in Rust. Run `sh test.sh` with Docker to lint the code, run unit tests, validate the app metadata and test the interface under headless Phoc. Screenshots go in `target/look`.

With [just](https://just.systems/) installed, `just` lists commands for these and other jobs, such as rebuilding the base map.

To build for a phone from another computer, use Docker, then install over SSH:

```sh
sh build.sh
sh install.sh user@phone
```

Docker builds for the host CPU by default. For an ARM64 phone on a different architecture, use `VANE_PLATFORM=linux/arm64 sh build.sh` for the first build. Docker needs ARM64 emulation for this.

To release, set the new version in `app/Cargo.toml` and the [app metadata](pkg/io.github.solidsilver.Vane.metainfo.xml), commit, and push a matching tag such as `v0.1.0`. CI then drafts the release.

## Data sources

- **Forecasts and place search:** [Open-Meteo](https://open-meteo.com/)
- **Air quality and smoke forecast:** [CAMS](https://ads.atmosphere.copernicus.eu/), through [Open-Meteo](https://open-meteo.com/en/docs/air-quality-api)
- **US alerts and station readings:** [National Weather Service](https://www.weather.gov/)
- **Radar and satellite images:** NOAA, through the [Iowa Environmental Mesonet](https://mesonet.agron.iastate.edu/)
- **Smoke plumes:** [NOAA Hazard Mapping System](https://www.ospo.noaa.gov/products/land/hms.html)
- **Base map:** [Natural Earth](https://www.naturalearthdata.com/), [GeoNames](https://www.geonames.org/), and the [US Census Bureau](https://www.census.gov/geographies/mapping-files/time-series/geo/cartographic-boundary.html)

See [CREDITS.md](CREDITS.md) for the license terms.

## Privacy

Vane has no accounts, analytics, or server of its own. It sends place searches and forecast coordinates to Open-Meteo. It also sends coordinates to the US National Weather Service for places that may be in its coverage area. Map requests can reveal the area you’re viewing to Open-Meteo, NOAA, and the Iowa Environmental Mesonet.

GPS is off by default. When you turn it on, Vane rounds latitude and longitude to two decimal places before saving or sending them. Turning it off clears the saved location and associated cache entries.

By default, Vane stores settings and saved places in `~/.config/vane` and downloaded weather in `~/.local/share/vane`.

## AI use

<a href="https://0rwx.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/ai-use/AI-X-dark.svg"><img src="docs/ai-use/AI-X-light.svg" alt="0rwx: X, AI made" width="96"></picture></a>

This project is rated **X (AI made)** on the [0rwx scale](https://0rwx.com/). The code was written with Claude Opus 5.6, Gemini 4 Neon and GPT 6.2 Sol, and reviewed with GPT 6.3 Astra.

I directed the design and features, and tested the app on my OnePlus 6T over several rounds of feedback, but I did not review the code line by line. Automated checks also run it in a headless Phosh compositor.

## License

Vane is free software under the [GNU General Public License](LICENSE), version 3 or (at your option) any later version. It comes with no warranty.

The bundled font and map data, the weather services, and the libraries have their own terms. See [CREDITS.md](CREDITS.md). Open-Meteo's free service, which Vane uses, is for non-commercial use only.
