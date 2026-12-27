//! Hourly model values on a small grid over the map: wind, temperature, and precipitation from the
//! Open-Meteo forecast, and fine particles from its air-quality model.
use crate::cache::Cache;
use crate::imagery::fetch_cached;
use crate::map::{Viewport, project};
use crate::model::{PrecipKind, classify_precip_kind};
use serde_json::Value;

/// Points on each side of the grid.
pub const GRID: usize = 5;
/// The map shows up to 24 h ahead. The rest covers a cached reply and the hour each sum looks back on.
const HOURS_AHEAD: usize = 27;
const HOURS_BACK: usize = 3;
const HOUR: i64 = 3600;

/// A value that can be averaged between grid points and between hours.
pub trait Blend: Copy {
    /// `parts` are values with weights that add up to 1.
    fn blend(parts: &[(Self, f64)]) -> Self;
}

impl Blend for f64 {
    fn blend(parts: &[(Self, f64)]) -> Self {
        parts.iter().map(|(v, k)| v * k).sum()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub temp_c: f64,
    pub wind_kmh: f64,
    /// `None` when the model did not say.
    pub gust_kmh: Option<f64>,
    /// Where the wind comes from.
    pub from_deg: f64,
    /// What falls in the hour that starts here. `None` when the model did not say.
    pub precip_mm: Option<f64>,
    /// How melted precipitation is, or would be if it is dry: 0 is snow, 1 a mix, 2 rain. A number rather
    /// than a kind, so the line between kinds runs smoothly between grid points.
    pub melt: f64,
    /// Share of freezing rain, 0 to 1.
    pub ice: f64,
}

impl Reading {
    pub fn kind(&self) -> PrecipKind {
        match self.melt {
            _ if self.ice >= 0.5 => PrecipKind::Freezing,
            m if m <= 0.5 => PrecipKind::Snow,
            m if m <= 1.5 => PrecipKind::Mixed,
            _ => PrecipKind::Rain,
        }
    }
}

impl Blend for Reading {
    fn blend(parts: &[(Self, f64)]) -> Self {
        let sum = |f: &dyn Fn(&Self) -> f64| parts.iter().map(|(p, k)| f(p) * k).sum::<f64>();
        // Average the wind as a vector, so 350° and 10° give 0°
        let u = sum(&|p| p.wind_kmh * p.from_deg.to_radians().sin());
        let v = sum(&|p| p.wind_kmh * p.from_deg.to_radians().cos());
        // Unknown if any part is
        let all = |f: &dyn Fn(&Self) -> Option<f64>| {
            parts
                .iter()
                .filter(|(_, k)| *k > 0.0)
                .map(|(p, k)| Some(f(p)? * k))
                .sum::<Option<f64>>()
        };
        Self {
            temp_c: sum(&|p| p.temp_c),
            wind_kmh: u.hypot(v),
            gust_kmh: all(&|p| p.gust_kmh),
            from_deg: u.atan2(v).to_degrees().rem_euclid(360.0),
            precip_mm: all(&|p| p.precip_mm),
            melt: sum(&|p| p.melt),
            ice: sum(&|p| p.ice),
        }
    }
}

/// `GRID`×`GRID` values at one moment, north-west first, evenly spaced on the map.
#[derive(Debug, Clone)]
pub struct Grid<T> {
    pub points: Vec<Option<T>>,
    /// Corner grid points in world coordinates (x0, y0, x1, y1).
    pub frame: (f64, f64, f64, f64),
}

impl<T: Blend> Grid<T> {
    /// Bilinear value between grid points, or `None` outside the grid or next to a gap.
    pub fn at(&self, lat: f64, lon: f64) -> Option<T> {
        let (x, y) = project(lat, lon);
        self.sample(x, y, 0.51)
    }

    pub fn at_world(&self, x: f64, y: f64) -> Option<T> {
        self.sample(x, y, 0.51)
    }

    /// Like [`Self::at_world`], holding the edge value for a short way outside the grid.
    pub fn near_world(&self, x: f64, y: f64) -> Option<T> {
        self.sample(x, y, 2.5)
    }

    /// `slack` is how many cells outside the corner points still read the edge.
    fn sample(&self, x: f64, y: f64, slack: f64) -> Option<T> {
        let (x0, y0, x1, y1) = self.frame;
        if (x1 - x0).abs() < 1e-9 || (y1 - y0).abs() < 1e-9 {
            return None;
        }
        // The copy of the world nearest the grid, so a point just past the western edge stays there
        let x = x - (x - (x0 + x1) / 2.0).round();
        let last = (GRID - 1) as f64;
        let (gx, gy) = ((x - x0) / (x1 - x0) * last, (y - y0) / (y1 - y0) * last);
        if !(-slack..=last + slack).contains(&gx) || !(-slack..=last + slack).contains(&gy) {
            return None;
        }
        let (gx, gy) = (gx.clamp(0.0, last), gy.clamp(0.0, last));
        let (c, r) = ((gx as usize).min(GRID - 2), (gy as usize).min(GRID - 2));
        let (fx, fy) = (gx - c as f64, gy - r as f64);
        let p = |dr: usize, dc: usize| self.points[(r + dr) * GRID + c + dc];
        Some(T::blend(&[
            (p(0, 0)?, (1.0 - fx) * (1.0 - fy)),
            (p(0, 1)?, fx * (1.0 - fy)),
            (p(1, 0)?, (1.0 - fx) * fy),
            (p(1, 1)?, fx * fy),
        ]))
    }
}

/// One grid per hour. `error` is set when this is an older copy.
#[derive(Debug, Clone)]
pub struct Series<T> {
    pub start: i64,
    pub hours: Vec<Vec<Option<T>>>,
    pub frame: (f64, f64, f64, f64),
    pub error: Option<String>,
}

impl<T: Blend> Series<T> {
    /// The grid at `ts`, averaged between the hours around it, or `None` outside the series.
    pub fn at_time(&self, ts: i64) -> Option<Grid<T>> {
        let i = usize::try_from((ts - self.start).div_euclid(HOUR)).ok()?;
        let f = (ts - self.start).rem_euclid(HOUR) as f64 / HOUR as f64;
        let a = self.hours.get(i)?;
        let points = if f == 0.0 {
            a.clone()
        } else {
            let b = self.hours.get(i + 1)?;
            a.iter()
                .zip(b)
                .map(|(a, b)| Some(T::blend(&[((*a)?, 1.0 - f), ((*b)?, f)])))
                .collect()
        };
        Some(Grid {
            points,
            frame: self.frame,
        })
    }
}

/// Grid positions across the viewport, rounded to 0.01° so requests repeat and stay approximate.
pub fn grid_points(v: &Viewport) -> Vec<(f64, f64)> {
    let at = |i: usize, len: f64| (i as f64 + 0.5) / GRID as f64 * len;
    let r = |d: f64| (d * 100.0).round() / 100.0;
    (0..GRID * GRID)
        .map(|i| {
            let (lat, lon) = v.to_lat_lon(at(i % GRID, v.w), at(i / GRID, v.h));
            (r(lat), r(lon))
        })
        .collect()
}

fn query(points: &[(f64, f64)], hourly: &str) -> String {
    let join = |f: fn(&(f64, f64)) -> f64| {
        points
            .iter()
            .map(|p| format!("{:.2}", f(p)))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "latitude={}&longitude={}&hourly={hourly}&past_hours={HOURS_BACK}&forecast_hours={HOURS_AHEAD}\
         &timezone=GMT&timeformat=unixtime",
        join(|p| p.0),
        join(|p| p.1)
    )
}

pub fn model_url(points: &[(f64, f64)]) -> String {
    // Ten variables or fewer count as one call per point
    let q = query(
        points,
        "temperature_2m,wind_speed_10m,wind_direction_10m,wind_gusts_10m,precipitation,snowfall,weather_code,\
         wet_bulb_temperature_2m",
    );
    format!("https://api.open-meteo.com/v1/forecast?{q}")
}

pub fn particles_url(points: &[(f64, f64)]) -> String {
    let q = query(points, "pm2_5");
    format!("https://air-quality-api.open-meteo.com/v1/air-quality?{q}")
}

fn fetch<T>(
    cache: Option<&Cache>,
    name: &str,
    url: &str,
    points: &[(f64, f64)],
    max_age_sec: i64,
    parse: impl Fn(&Value, &[(f64, f64)]) -> Result<Series<T>, String>,
) -> Result<Series<T>, String> {
    let key = format!("{name}:{:?}{:?}", points.first(), points.last());
    let got = fetch_cached(cache, &key, url, max_age_sec, |b| {
        serde_json::from_slice(b).is_ok_and(|v| parse(&v, points).is_ok())
    })?;
    let v = serde_json::from_slice(&got.bytes).map_err(|_| "Unexpected reply from server".to_string())?;
    let mut series = parse(&v, points)?;
    series.error = got.error;
    Ok(series)
}

pub fn fetch_model(cache: Option<&Cache>, points: &[(f64, f64)]) -> Result<Series<Reading>, String> {
    fetch(cache, "model", &model_url(points), points, 900, parse_model)
}

/// Fine particles (PM2.5) near the ground, in µg/m³.
pub fn fetch_particles(cache: Option<&Cache>, points: &[(f64, f64)]) -> Result<Series<f64>, String> {
    fetch(
        cache,
        "particles",
        &particles_url(points),
        points,
        3600,
        parse_particles,
    )
}

/// How melted precipitation is at this wet-bulb temperature. Falling snow cools to it, so it tells rain from
/// snow better than air temperature does. Snow reaches the ground up to about 0.3 °C, and rain from 1.5 °C.
fn melt_at(wet_bulb_c: f64) -> f64 {
    ((wet_bulb_c - 0.3) / 1.2 + 0.5).clamp(0.0, 2.0)
}

pub fn parse_model(v: &Value, asked: &[(f64, f64)]) -> Result<Series<Reading>, String> {
    // Sums cover the hour before their time, so each hour takes them from the next one
    parse_series(v, asked, 1, |hourly, i| {
        let n = |k: &str, i: usize| hourly[k][i].as_f64();
        let temp_c = n("temperature_2m", i)?;
        let wind_kmh = n("wind_speed_10m", i)?;
        let next = i + 1;
        let precip_mm = n("precipitation", next).map(|p| p.max(0.0));
        let melt = melt_at(n("wet_bulb_temperature_2m", i).unwrap_or(temp_c));
        // When something falls, the model's own weather says what it is
        let kind = match precip_mm {
            Some(p) if p >= 0.05 => classify_precip_kind(
                n("weather_code", next).unwrap_or(0.0) as u8,
                n("temperature_2m", next).unwrap_or(temp_c),
                n("snowfall", next).unwrap_or(0.0),
                p,
                p,
            ),
            _ => PrecipKind::None,
        };
        let melt = match kind {
            PrecipKind::Snow => melt.min(0.5),
            PrecipKind::Mixed => melt.clamp(0.51, 1.5),
            PrecipKind::Rain => melt.max(1.51),
            PrecipKind::None | PrecipKind::Freezing => melt,
        };
        Some(Reading {
            temp_c,
            wind_kmh,
            gust_kmh: n("wind_gusts_10m", i),
            from_deg: n("wind_direction_10m", i)?,
            precip_mm,
            melt,
            ice: f64::from(u8::from(kind == PrecipKind::Freezing)),
        })
    })
}

pub fn parse_particles(v: &Value, asked: &[(f64, f64)]) -> Result<Series<f64>, String> {
    parse_series(v, asked, 0, |hourly, i| hourly["pm2_5"][i].as_f64())
}

/// Open-Meteo answers several coordinates with an array in request order. The last `spare` hours are
/// only read by the hours before them.
fn parse_series<T>(
    v: &Value,
    asked: &[(f64, f64)],
    spare: usize,
    read: impl Fn(&Value, usize) -> Option<T>,
) -> Result<Series<T>, String> {
    const ODD: &str = "Unexpected reply from server";
    if let Some(reason) = v["reason"].as_str() {
        return Err(reason.to_string());
    }
    let list = v
        .as_array()
        .filter(|l| l.len() == asked.len() && l.len() == GRID * GRID)
        .ok_or(ODD)?;
    let times: Vec<i64> = list[0]["hourly"]["time"]
        .as_array()
        // Dropping a bad time would shift every later hour
        .and_then(|t| t.iter().map(Value::as_i64).collect())
        .unwrap_or_default();
    if times.len() <= spare
        || times.windows(2).any(|w| w[1] - w[0] != HOUR)
        || list
            .iter()
            .any(|p| p["hourly"]["time"] != list[0]["hourly"]["time"])
    {
        return Err(ODD.into());
    }
    let hours: Vec<Vec<Option<T>>> = (0..times.len() - spare)
        .map(|i| list.iter().map(|p| read(&p["hourly"], i)).collect())
        .collect();
    if hours.iter().flatten().all(Option::is_none) {
        return Err("No model data here".into());
    }
    let ((x0, y0), (x1, y1)) = (
        project(asked[0].0, asked[0].1),
        project(asked[asked.len() - 1].0, asked[asked.len() - 1].1),
    );
    Ok(Series {
        start: times[0],
        hours,
        // Unwrapped, so a grid across the date line still runs west to east
        frame: (x0, y0, if x1 < x0 { x1 + 1.0 } else { x1 }, y1),
        error: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const T0: i64 = 1_798_293_600;

    fn reply(points: &[(f64, f64)], edit: impl Fn(usize, &mut Value)) -> Value {
        points
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let mut v = json!({"latitude": p.0, "longitude": p.1, "hourly": {
                    "time": [T0, T0 + 3600, T0 + 7200],
                    "temperature_2m": [i as f64, i as f64 + 2.0, i as f64],
                    "wind_speed_10m": [20.0, 20.0, 20.0],
                    "wind_direction_10m": if i % 2 == 0 { [350, 10, 10] } else { [10, 10, 10] },
                    "wind_gusts_10m": [30.0, 40.0, 40.0],
                    "precipitation": [9.0, 0.0, 1.5], "snowfall": [0.0, 0.0, 1.0],
                    "weather_code": [61, 3, 73], "wet_bulb_temperature_2m": [5.0, -1.0, -1.0]}});
                edit(i, &mut v);
                v
            })
            .collect()
    }

    fn view() -> Viewport {
        Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0)
    }

    #[test]
    fn one_request_reads_between_points_and_hours() {
        let pts = grid_points(&view());
        assert_eq!(pts.len(), 25);
        assert!(pts[0].0 > pts[24].0 && pts[0].1 < pts[24].1, "north-west first");
        let vars = model_url(&pts)
            .split("hourly=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .split(',')
            .count();
        assert!(vars <= 10, "more would cost extra calls");

        let s = parse_model(&reply(&pts, |_, _| ()), &pts).unwrap();
        assert_eq!(s.hours.len(), 2, "the last hour only completes the one before");
        let grid = s.at_time(T0).unwrap();
        let mid = grid.at(pts[12].0, pts[12].1).unwrap();
        // Grid positions are rounded, so the middle is off by up to 0.01°
        assert!((mid.temp_c - 12.0).abs() < 0.1 && (mid.from_deg - 350.0).abs() < 1.0);
        // Halfway between 350° and 10° is north, not south
        let half = grid.at(pts[12].0, (pts[12].1 + pts[13].1) / 2.0).unwrap();
        assert!((half.temp_c - 12.5).abs() < 0.1);
        assert!(half.from_deg < 1.0 || half.from_deg > 359.0, "{}", half.from_deg);
        assert!(grid.at(30.0, -80.0).is_none());
        // Just outside the western edge reads the edge
        assert!(grid.at(pts[10].0, pts[10].1 - 0.05).is_some());

        // Halfway between hours, and nothing outside them
        let later = s.at_time(T0 + 1800).unwrap().points[12].unwrap();
        assert!((later.temp_c - 13.0).abs() < 1e-9 && (later.gust_kmh.unwrap() - 35.0).abs() < 1e-9);
        assert!(later.from_deg < 1e-6 || later.from_deg > 359.9);
        assert!(s.at_time(T0 - 1).is_none() && s.at_time(T0 + 3601).is_none());
    }

    #[test]
    fn precipitation_belongs_to_the_hour_it_falls_in() {
        let pts = grid_points(&view());
        let s = parse_model(&reply(&pts, |_, _| ()), &pts).unwrap();
        let at = |t| s.at_time(t).unwrap().points[0].unwrap();
        // Dry, so the wet-bulb temperature says what would fall
        assert_eq!((at(T0).precip_mm, at(T0).kind()), (Some(0.0), PrecipKind::Rain));
        assert_eq!(
            (at(T0 + 3600).precip_mm, at(T0 + 3600).kind()),
            (Some(1.5), PrecipKind::Snow)
        );
        let melted = [-2.0, 0.3, 0.9, 4.0].map(melt_at);
        assert_eq!(melted, [0.0, 0.5, 1.0, 2.0]);

        // Between rain and snow lies a mix, and freezing rain is never averaged into plain rain
        let (rain, snow) = (at(T0), at(T0 + 3600));
        let kind = |a: Reading, b: Reading, f: f64| Reading::blend(&[(a, 1.0 - f), (b, f)]).kind();
        assert_eq!(kind(rain, snow, 0.5), PrecipKind::Mixed);
        assert_eq!(kind(rain, snow, 0.95), PrecipKind::Snow);
        let ice = Reading { ice: 1.0, ..rain };
        assert_eq!(kind(ice, rain, 0.2), PrecipKind::Freezing);
    }

    #[test]
    fn gaps_and_errors_are_not_values() {
        let pts = grid_points(&view());
        let gap = reply(&pts, |i, v| {
            if i == 12 {
                v["hourly"]["temperature_2m"][0] = Value::Null;
            }
            if i == 3 {
                v["hourly"]["precipitation"][1] = Value::Null;
                v["hourly"]["wind_gusts_10m"][0] = Value::Null;
            }
        });
        let grid = parse_model(&gap, &pts).unwrap().at_time(T0).unwrap();
        assert!(grid.points[12].is_none() && grid.points[11].is_some());
        assert!(grid.at(pts[12].0, pts[12].1).is_none());
        assert_eq!(grid.points[3].unwrap().precip_mm, None, "unknown is not dry");
        assert_eq!(
            grid.points[3].unwrap().gust_kmh,
            None,
            "nor is it the steady wind"
        );
        let late = reply(&pts, |_, v| v["hourly"]["time"][0] = Value::Null);
        assert!(parse_model(&late, &pts).is_err(), "hours would shift");
        let err = json!({"error": true, "reason": "Minutely API request limit exceeded."});
        assert!(parse_model(&err, &pts).unwrap_err().contains("limit"));
        assert!(parse_model(&json!([]), &pts).is_err());
        assert!(
            parse_particles(&reply(&pts, |_, _| ()), &pts).is_err(),
            "no pm2_5"
        );
    }
}
