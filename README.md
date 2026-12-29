<img src="pkg/io.github.solidsilver.Vane.svg" width="64" height="64" alt="">

# Vane

A tool-grade weather instrument for Linux phones and desktops, built first for a OnePlus 6T running Phosh.

![Vane on a phone: the next 12 hours, a picked time in the next 2 days, the map with precipitation and wind, and an alert (sample data)](docs/screenshots.png)

One continuous time strip from now to day ten — vertical on phones, horizontal on wide windows — paired with a multi-layer offline-basemap weather map, built with Rust, GTK4, libadwaita, and custom Cairo/GSK drawing:

- **Honest uncertainty:** Temperature is drawn as an ensemble spread band (80% p10–p90 or 50% p25–p75). Without a fresh station reading, an uncertain current temperature becomes a range (e.g. `26–35°`), and a picked hour spells out its likely range. Past day 3, timestamps become honest parts of day (`Thu 31, afternoon`).
- **Solid expected, hollow high-end:** Precipitation bars show expected intensity solid and high-end p90 as an outline; uncertain snow draws hollow only, and freezing rain is flagged distinctly. A dashed `32°` freezing line marks rain/snow transitions.
- **Daylight as paper:** Clear daylight is brightest, overcast is dimmer, night is pure OLED black in dark mode. Daylight, cloud shading, and the likely range can each be turned off.
- **Any length of time:** Pinch the graph, or use the slider, to show from 6 hours to 10 days, and keep the lengths you use. One finger picks a time; two fingers scroll. The next 90 minutes come in quarter hours.
- **Alerts taken apart:** National Weather Service alerts follow a pattern, so Vane pulls out the figures (`Gusts 45–55 mph`), the impacts, and what to do, and picks out the right alert when several are written as one. Text that does not fit is shown whole, and the original is always a tap away.
- **Layered map:** pick one color, add any marks, and move one time slider from 2 hours ago to 24 hours ahead. Colors are **Precip** (NEXRAD radar up to now, then the forecast, tinted by rain, snow, or ice), **Clouds** (GOES infrared), **Smoke** (NOAA plumes, then PM2.5 forecast), **Temp**, and wind **Speed**. Marks are free-floating **wind streaks**, faster **gust streaks**, and **NWS alerts**. Pan, pinch, fling, and tap to read everything on show. The base map is bundled and works offline (2 MB, Natural Earth, US Census, GeoNames, no API key).
- **US-first, keyless data & alerts:** Live NWS METAR observations (`KGEG`, etc.) and official CAP alerts, Open-Meteo 11-day forecast + 31-run GFS ensemble + 15-min precipitation + US AQI/PM2.5, SQLite WAL cache with offline degradation, opt-in GeoClue2 GPS + saved places, and a systemd user timer (`vane --check-alerts`) for native Phosh notifications.

## Source

| Part | Job |
| --- | --- |
| [core](core/src/lib.rs) | Pure-Rust engine: NWS obs & alerts, Open-Meteo forecast/ensemble/AQI/geocoding, IEM NEXRAD & GOES imagery, NOAA smoke & hazard polygons, bundled vector basemap, SQLite WAL cache |
| [app](app/src/main.rs) | GTK4 + libadwaita UI: [strip](app/src/strip.rs) vertical/horizontal time graph, [range](app/src/range.rs) its length and options, [glyph](app/src/glyph.rs) sky and line icons, [alert_sheet](app/src/alert_sheet.rs) alerts, [map_view](app/src/map_view.rs) / [map_canvas](app/src/map_canvas.rs) / [map_draw](app/src/map_draw.rs) / [map_wind](app/src/map_wind.rs) layered map, [location](app/src/location.rs) GeoClue2 GPS, [notify](app/src/notify.rs) Phosh notifications |
| [tools](tools/build_basemap.py) | Rebuilds the bundled offline vector map (`core/data/basemap.bin`) |
| [design](design) | Interactive UI mockups and Vane icon explorations |

## Build and run

You need Linux with Rust 1.92 or later, GTK 4.16, libadwaita 1.10, Pango 1.56, SQLite, CMake, and a C compiler.

```sh
# Alpine or postmarketOS
sudo apk add rust cargo cmake pkgconf gtk4.0-dev libadwaita-dev sqlite-dev
# Fedora
sudo dnf install rust cargo cmake gcc gtk4-devel libadwaita-devel sqlite-devel
# Arch
sudo pacman -S rust cmake pkgconf gtk4 libadwaita sqlite

cargo build --release
WEATHER_FONTS=pkg/fonts target/release/vane   # try it
bash install.sh                               # or install it for your user, in ~/.local
```

`install.sh` also turns on a systemd user timer that checks for US weather alerts every 15 minutes. Without systemd the app works, but alerts only show while it is open.

### On a phone, from another computer

With Docker, no other packages are needed. The first run builds an Alpine image, which takes a while.

```sh
sh build.sh                    # target/phone/release/vane, for Alpine-based systems such as postmarketOS
bash install.sh user@phone     # copies it over SSH
```

The build is for the CPU type of the computer. For an ARM64 phone, build on an ARM64 computer or set `VANE_PLATFORM=linux/arm64`.

### Checks

`sh test.sh` runs the linters, the unit tests, and the app itself inside a headless Phosh compositor, and leaves screenshots in `target/look`. It needs Docker.

## Privacy

Vane has no accounts, no analytics, and no server of its own. To get weather it sends these to the services in [CREDITS.md](CREDITS.md):

- **Your places**, to Open-Meteo and, in the US, the National Weather Service. GPS is off until you turn it on, and is rounded to about 1 km before it is stored or sent.
- **The area the map shows**, to Open-Meteo, NOAA, and the Iowa Environmental Mesonet.
- **What you type in the place search**, to Open-Meteo.

Places and downloaded weather stay in `~/.config/vane` and `~/.local/share/vane`, which only your user can open. Turning GPS off deletes the stored location and the downloads that could reveal it.

## AI use

<a href="https://0rwx.com/"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/ai-use/AI-X-dark.svg"><img src="docs/ai-use/AI-X-light.svg" alt="0rwx: X, AI made" width="96"></picture></a>

This project is rated **X (AI made)** on the [0rwx scale](https://0rwx.com/). The code was written with Claude Opus 5.6, Gemini 4 Neon and GPT 6.2 Sol, and reviewed with GPT 6.3 Astra.

A person directed the design and features, and tested the app on a OnePlus 6T over several rounds of feedback, but did not review the code line by line. Automated checks also run it in a headless Phosh compositor.

## License

Vane is free software under the [GNU General Public License](LICENSE), version 3 or (at your option) any later version. It comes with no warranty.

The bundled font and map data, the weather services, and the libraries have their own terms. See [CREDITS.md](CREDITS.md). Open-Meteo's free service, which Vane uses, is for non-commercial use only.
