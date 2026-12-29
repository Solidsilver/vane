//! Made-up but repeatable map data around Spokane, for the screenshot checks. Never in a normal build.
//! Colours and formats match the live services, so the same readers run on both.
use serde_json::{Value, json};
use weather_core::grid::{Reading, Series, grid_points, parse_model, parse_particles};
use weather_core::imagery::{Latest, n0q_rgb};
use weather_core::map::{Bounds, Viewport, unproject};
use weather_core::overlays::{MapAlerts, Smoke, join_alerts, parse_smoke_kml};
use weather_core::sample;

pub fn latest(now: i64) -> Latest {
    Latest {
        ts: now - now.rem_euclid(300) - 300,
        error: None,
    }
}

/// Smooth repeatable noise in 0..1.
fn noise(x: f64, y: f64) -> f64 {
    let at = |x: f64, y: f64| {
        let n = (x * 127.1 + y * 311.7).sin() * 43_758.545;
        n - n.floor()
    };
    let (xi, yi) = (x.floor(), y.floor());
    let s = |t: f64| t * t * (3.0 - 2.0 * t);
    let (fx, fy) = (s(x - xi), s(y - yi));
    let top = at(xi, yi) * (1.0 - fx) + at(xi + 1.0, yi) * fx;
    let bottom = at(xi, yi + 1.0) * (1.0 - fx) + at(xi + 1.0, yi + 1.0) * fx;
    top * (1.0 - fy) + bottom * fy
}

fn cloudy(x: f64, y: f64) -> f64 {
    noise(x, y) * 0.5 + noise(x * 2.3, y * 2.3) * 0.3 + noise(x * 5.1, y * 5.1) * 0.2
}

fn tile((z, x, y): (u8, u32, u32), color: impl Fn(f64, f64) -> Option<(u8, u8, u8)>) -> Vec<u8> {
    let n = f64::from(1u32 << z) * 256.0;
    let mut out = Vec::with_capacity(256 * 256 * 4);
    for py in 0..256u32 {
        for px in 0..256u32 {
            let (lat, lon) = unproject(f64::from(x * 256 + px) / n, f64::from(y * 256 + py) / n);
            match color(lat, lon) {
                Some((r, g, b)) => out.extend([b, g, r, 255]),
                None => out.extend([0; 4]),
            }
        }
    }
    out
}

/// A snow band west of Spokane, moving east by about 0.5° an hour.
pub fn radar_tile(spot: (u8, u32, u32), age_sec: i64) -> Vec<u8> {
    let shift = age_sec as f64 / 3600.0 * 0.5;
    tile(spot, |lat, lon| {
        let lon = lon + shift;
        let off = (lon + 117.9 - (lat - 47.6) * 0.45) / 0.8;
        let v = 46.0 * (-off * off).exp() * (0.45 + 0.9 * cloudy(lon * 3.0, lat * 4.0)) - 4.0;
        (v > 1.0).then(|| n0q_rgb(v))
    })
}

pub fn satellite_tile(spot: (u8, u32, u32)) -> Vec<u8> {
    let pal = include_bytes!("../../core/data/goes_ir.pal");
    tile(spot, |lat, lon| {
        let c = cloudy(lon * 0.8, lat * 1.3 + lon * 0.4);
        let kelvin = 292.0 - 95.0 * (c * 1.25 - 0.12).clamp(0.0, 1.0);
        let i = if kelvin < 242.0 {
            418.0 - kelvin
        } else {
            (330.0 - kelvin) * 2.0
        } as usize
            * 3;
        Some((pal[i], pal[i + 1], pal[i + 2]))
    })
}

/// The snow scene's alerts plus a wind warning and a flood watch, joined as live ones are.
pub fn alerts(bounds: Bounds, now: i64) -> MapAlerts {
    let feature = |id: &str, event: &str, ring: Value| {
        json!({
            "geometry": {"type": "Polygon", "coordinates": [ring]},
            "properties": {"id": id, "status": "Actual", "event": event, "severity": "Severe",
                "headline": format!("{event} until 22:00 PST"),
                "description": "* WHAT...West winds 35 to 45 mph with gusts to 60 mph expected.\n\n* WHERE...Moses Lake Area and Upper Columbia Basin.\n\n* IMPACTS...Damaging winds could blow down trees and power lines. Travel could be difficult.",
                "instruction": "Secure loose objects and expect power outages.",
                "onset": "2026-12-26T12:00:00-08:00", "ends": "2026-12-27T22:00:00-08:00",
                "expires": "2026-12-27T22:00:00-08:00", "areaDesc": "Eastern Washington"}
        })
    };
    let snow = json!([
        [-118.2, 48.05],
        [-117.6, 48.1],
        [-117.04, 48.05],
        [-117.04, 47.45],
        [-117.3, 47.26],
        [-117.82, 47.26],
        [-117.82, 47.58],
        [-118.1, 47.62],
        [-118.2, 48.05]
    ]);
    let api = json!({"features": [
        feature("fx.wind", "High Wind Warning", json!([[-119.4, 47.2], [-118.7, 47.25], [-118.25, 47.1], [-118.2, 46.75],
            [-118.6, 46.6], [-119.3, 46.65], [-119.4, 47.2]])),
        feature("fx.flood", "Flood Watch", json!([[-116.9, 47.3], [-116.2, 47.35], [-115.8, 47.0], [-116.3, 46.6],
            [-116.95, 46.75], [-116.9, 47.3]]))
    ]});
    let mut list = join_alerts(Some(&api), None, now);
    let winter = sample::by_name("snow").alerts.swap_remove(0);
    let mut with_shape = list[0].clone();
    with_shape.shapes = weather_core::map::parse_geometry(&json!({"type": "Polygon", "coordinates": [snow]}));
    with_shape.alert = winter;
    list.insert(0, with_shape);
    MapAlerts {
        bounds,
        fetched_at: now,
        alerts: list,
        error: None,
    }
}

/// Wildfire smoke from the Cascades across the Columbia Basin.
pub fn smoke(now: i64) -> Smoke {
    let plume = |density: &str, coords: &str| {
        format!(
            "<Placemark><description>Start Time: 2026360 1600UTC<br>End Time: 2026360 2130UTC<br>Density: {density}<br></description>\
             <Polygon><coordinates>{coords}</coordinates></Polygon></Placemark>"
        )
    };
    let kml = [
        plume(
            "Light",
            "-121.2,49.0,0 -118.5,49.3,0 -116.0,48.9,0 -114.6,48.0,0 -115.6,46.9,0 -118.0,46.4,0 -120.6,46.7,0 -121.6,47.8,0",
        ),
        plume(
            "Medium",
            "-120.4,48.5,0 -118.3,48.6,0 -116.7,48.1,0 -116.6,47.4,0 -118.2,47.0,0 -120.0,47.3,0",
        ),
        plume("Heavy", "-119.7,48.2,0 -118.4,48.2,0 -117.6,47.9,0 -118.1,47.5,0 -119.3,47.7,0"),
    ]
    .concat();
    Smoke {
        day: now.div_euclid(86_400) * 86_400,
        plumes: parse_smoke_kml(&kml),
        error: None,
    }
}

/// 30 hourly values per point from `f(lat, lon, hours from now)`.
fn hourly(v: &Viewport, now: i64, f: impl Fn(f64, f64, f64) -> Value) -> (Vec<(f64, f64)>, Value) {
    let points = grid_points(v);
    let start = now - now.rem_euclid(3600) - 3 * 3600;
    let reply = points
        .iter()
        .map(|&(lat, lon)| {
            let mut hourly = json!({});
            for i in 0..30i64 {
                let mut row = f(lat, lon, i as f64 - 3.0);
                row["time"] = json!(start + i * 3600);
                for (k, v) in row.as_object().expect("a row is an object") {
                    if hourly[k].is_null() {
                        hourly[k] = json!([]);
                    }
                    hourly[k].as_array_mut().expect("just made").push(v.clone());
                }
            }
            json!({ "hourly": hourly })
        })
        .collect();
    (points, reply)
}

/// A front crosses from the west in the evening: the wind turns north-west and snow follows.
pub fn model(v: &Viewport, now: i64) -> Series<Reading> {
    let (points, reply) = hourly(v, now, |lat, lon, t| {
        let n = noise(lon * 1.7, lat * 1.9);
        let front = ((t - 4.0 - (lon + 119.5)) / 3.0).clamp(0.0, 1.0);
        let temp = (47.4 - lat) * 4.0 + 0.5 + n * 3.0 - front * 3.0;
        let off = lon + 121.0 - t * 0.5;
        let precip = (4.0 * (-off * off).exp() * (0.4 + n)).max(0.0);
        json!({
            "temperature_2m": temp,
            "wet_bulb_temperature_2m": temp - 1.0,
            "wind_speed_10m": if n < 0.12 { 1.0 } else { 8.0 + n * 38.0 + front * 12.0 },
            "wind_direction_10m": (215.0 + n * 60.0 + front * 50.0).round(),
            "wind_gusts_10m": 16.0 + n * 60.0 + front * 25.0,
            "precipitation": precip,
            "snowfall": if temp < 0.5 { precip * 0.7 } else { 0.0 },
            "weather_code": if precip < 0.1 { 3 } else if temp < 0.5 { 73 } else { 63 },
        })
    });
    parse_model(&reply, &points).expect("fixture reply is well formed")
}

/// Smoke drifting east through the day.
pub fn particles(v: &Viewport, now: i64) -> Series<f64> {
    let (points, reply) = hourly(v, now, |lat, lon, t| {
        let (x, y) = ((lon + 119.0 - t * 0.12) / 1.3, (lat - 47.6) / 0.8);
        json!({ "pm2_5": 4.0 + 90.0 * (-x * x - y * y).exp() })
    });
    parse_particles(&reply, &points).expect("fixture reply is well formed")
}
