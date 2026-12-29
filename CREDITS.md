# Credits

Vane's own code, app icon, and layers icon are under the [GPL, version 3 or later](LICENSE). Everything else keeps its own terms.

## Weather and place search

| What | Source and terms |
| --- | --- |
| Forecast, model ensemble, place search | [Open-Meteo](https://open-meteo.com/en/license), CC BY 4.0. Vane calculates forecast ranges from the ensemble and interpolates between locations and hours |
| Air quality and smoke forecast | [CAMS](https://ads.atmosphere.copernicus.eu/) through [Open-Meteo](https://open-meteo.com/en/docs/air-quality-api), CC BY 4.0 |
| Alerts and station measurements | [US National Weather Service](https://www.weather.gov/disclaimer), public domain |
| Radar and satellite images | NOAA, through the [Iowa Environmental Mesonet](https://mesonet.agron.iastate.edu/) at Iowa State University |
| Smoke plumes and alert boundaries | [NOAA](https://www.ospo.noaa.gov/products/land/hms.html), public domain |

**Open-Meteo's free service is for non-commercial use only**, with limits of 600 calls a minute, 5,000 an hour, and 10,000 a day. Commercial use of the service requires a [paid Open-Meteo plan](https://open-meteo.com/en/pricing).

## Bundled map data, color tables and font

| What | Where | Source and terms |
| --- | --- | --- |
| City names, positions, and populations | `core/data/basemap.bin`, `design/mockups/*.html` | [GeoNames](https://www.geonames.org/) `cities5000`, [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Vane filters, reprojects and rounds the data |
| Coast, lakes, rivers, borders, roads | `core/data/basemap.bin`, `design/mockups/*.html` | [Natural Earth](https://www.naturalearthdata.com/about/terms-of-use/), public domain. Simplified |
| US county lines | `core/data/basemap.bin`, `design/mockups/*.html` | [US Census Bureau](https://www.census.gov/geographies/mapping-files/time-series/geo/cartographic-boundary.html) cartographic boundaries 2023, public domain. Simplified |
| Radar and satellite color tables | `core/data/n0q.pal`, `core/data/goes_ir.pal` | [Iowa Environmental Mesonet](https://mesonet.agron.iastate.edu/), whose [data is public domain](https://mesonet.agron.iastate.edu/disclaimer.php). Used to turn image colors back into readings |
| Sofia Sans Extra Condensed | `pkg/fonts` | The Sofia Sans Project Authors, [SIL Open Font License 1.1](pkg/fonts/SofiaSans-OFL.txt) |

[tools/build_basemap.py](tools/build_basemap.py) rebuilds the base map from GeoNames, Natural Earth and US Census Bureau data.

None of these sources endorse Vane.

## Libraries

Rust crates and their licenses are in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt), written by [tools/licenses.py](tools/licenses.py). GTK, libadwaita, Pango, and SQLite come from the system.
