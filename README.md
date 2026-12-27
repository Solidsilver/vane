<img src="pkg/mobi.wilson.Vane.svg" width="64" height="64" alt="">

# Vane

A tool-grade weather instrument for Linux phones and desktops, built first for the OnePlus 6T on Nura (Phosh).

One continuous time strip from now to day ten — vertical on phones, horizontal on wide windows — paired with a multi-layer offline-basemap weather map, built with Rust, GTK4, libadwaita, and custom Cairo/GSK drawing:

- **Honest uncertainty:** Temperature is drawn as an ensemble spread band (80% p10–p90 or 50% p25–p75). When spread widens past ~4°F, the hero reading becomes a range (e.g. `26–35°`). Past day 3, timestamps become honest parts of day (`Thu 31, afternoon`).
- **Solid expected, hollow high-end:** Precipitation bars show expected intensity solid and high-end p90 as an outline; uncertain snow draws hollow only, and freezing rain is flagged distinctly. A dashed `32°` freezing line marks rain/snow transitions.
- **Daylight as paper:** Clear daylight is brightest, overcast is dimmer, night is pure OLED black in dark mode. Short words and sunrise/sunset replace cartoon icons.
- **Layered map:** pick one color, add any marks, and move one time slider from 2 hours ago to 24 hours ahead. Colors are **Precip** (NEXRAD radar up to now, then the forecast, tinted by rain, snow, or ice), **Clouds** (GOES infrared), **Smoke** (NOAA plumes, then PM2.5 forecast), **Temp**, and wind **Speed**. Marks are free-floating **wind streaks**, faster **gust streaks**, and **NWS alerts**. Pan, pinch, fling, and tap to read everything on show. The base map is bundled and works offline (2 MB, Natural Earth, US Census, GeoNames, no API key).
- **US-first, keyless data & alerts:** Live NWS METAR observations (`KGEG`, etc.) and official CAP alerts, Open-Meteo 11-day forecast + 31-run GFS ensemble + 15-min precipitation + US AQI/PM2.5, SQLite WAL cache with offline degradation, opt-in GeoClue2 GPS + saved places, and a systemd user timer (`vane --check-alerts`) for native Phosh notifications.

## Source

| Part | Job |
| --- | --- |
| [core](core/src/lib.rs) | Pure-Rust engine: NWS obs & alerts, Open-Meteo forecast/ensemble/AQI/geocoding, IEM NEXRAD & GOES imagery, NOAA smoke & hazard polygons, bundled vector basemap, SQLite WAL cache |
| [app](app/src/main.rs) | GTK4 + libadwaita UI: [strip](app/src/strip.rs) vertical/horizontal time strip & 90-min bar, [map_view](app/src/map_view.rs) / [map_canvas](app/src/map_canvas.rs) / [map_draw](app/src/map_draw.rs) / [map_wind](app/src/map_wind.rs) layered map, [location](app/src/location.rs) GeoClue2 GPS, [notify](app/src/notify.rs) Phosh notifications |
| [tools](tools/build_basemap.py) | Rebuilds the bundled offline vector map (`core/data/basemap.bin`) |
| [design](design) | Interactive UI mockups and Vane icon explorations |

## Build and install

Needs Docker with the ARM64 `wilson-rust` and `phosh-build` images from `op6t-nura`.

```sh
sh test.sh                # fmt, clippy -D warnings, 31 unit tests, 23 headless Phosh screenshots + leak check
sh build.sh               # release ARM64 binary: target/phone/release/vane
sh install.sh [address]   # installs vane, icon, desktop entry, font, and systemd alert timer to ~/.local on wilson
```
