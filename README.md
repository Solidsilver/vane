<img src="pkg/mobi.wilson.Weather.svg" width="64" height="64" alt="">

# Linux Weather

A tool-grade weather instrument for Linux phones and desktops, built first for the OnePlus 6T on Nura (Phosh).

One continuous time strip from now to day ten — vertical on phones, horizontal on wide windows — built with Rust, GTK4, libadwaita, and custom Cairo/GSK drawing:

- **Honest uncertainty:** Temperature is drawn as an ensemble spread band (80% p10–p90 or 50% p25–p75). When spread widens past ~4°F, the hero reading becomes a range (e.g. `26–35°`). Past day 3, timestamps become honest parts of day (`Thu 31, afternoon`).
- **Solid expected, hollow high-end:** Precipitation bars show expected intensity solid and high-end p90 as an outline; uncertain snow draws hollow only. A dashed `32°` freezing line marks rain/snow transitions.
- **Daylight as paper:** Clear daylight is brightest, overcast is dimmer, night is pure OLED black in dark mode. Short words and sunrise/sunset replace cartoon icons.
- **Spokane & US-first data (zero API keys):** Live NWS METAR observations (`KGEG` etc.) and official CAP alerts (shown as an orange edge along covered hours), Open-Meteo 10-day forecast + GFS 31-member ensemble + 15-minute HRRR imminent precipitation + US AQI/PM2.5 wildfire smoke, and secondary IEM NEXRAD past-50m radar loops.
- **Offline-first & background alerts:** Local SQLite WAL cache with honest stale estimates when offline, optional GeoClue2 GPS + saved places, and a systemd user timer (`linux-weather --check-alerts`) for native Phosh severe-weather notifications.

## Source

| Part | Job |
| --- | --- |
| [core](core/src/lib.rs) | Pure-Rust engine: NWS obs & alerts, Open-Meteo forecast/ensemble/AQI/geocoding, IEM NEXRAD radar tiles, SQLite WAL cache |
| [app](app/src/main.rs) | GTK4 + libadwaita UI: [strip](app/src/strip.rs) vertical/horizontal time strip & 90-min HRRR bar, [radar_view](app/src/radar_view.rs) secondary NEXRAD dialog, [location](app/src/location.rs) GeoClue2 GPS, [notify](app/src/notify.rs) Phosh notifications |
| [design/mockups](design/mockups) | Early interactive explorations ([compare.html](design/mockups/compare.html), [opus-design.html](design/mockups/opus-design.html)) |

## Build and install

Needs Docker with the ARM64 `wilson-rust` and `phosh-build` images from `op6t-nura`.

```sh
sh test.sh                # fmt, clippy -D warnings, unit tests, and headless Phosh screenshots in target/look/
sh build.sh               # release ARM64 binary: target/phone/release/linux-weather
sh install.sh [address]   # installs binary, icon, desktop entry, font, and systemd alert timer to ~/.local on wilson
```
