//! Open-Meteo Forecast, 15-minutely precip, Ensemble spread, Air Quality, and Geocoding client.
use crate::model::{HourSlot, Min15Slot, Place, PrecipKind, SunEvent, classify_precip_kind};
use crate::time::{now_unix, parse_iso8601};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

const USER_AGENT: &str = "Vane/0.1 (+https://github.com/solidsilver/vane)";

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .https_only(true)
        .user_agent(USER_AGENT)
        .build()
        .into()
}

pub struct OpenMeteoData {
    pub utc_offset_sec: i32,
    pub hours: Vec<HourSlot>,
    pub minutely_15: Vec<Min15Slot>,
    pub sun_events: Vec<SunEvent>,
    pub has_ensemble: bool,
    pub ensemble_members: u16,
    pub has_aqi: bool,
}

fn coord_strings(place: &Place) -> (String, String) {
    // Round GPS coordinates to 2 decimals (~1.1 km) for location privacy
    if place.is_gps {
        (format!("{:.2}", place.lat), format!("{:.2}", place.lon))
    } else {
        (format!("{:.3}", place.lat), format!("{:.3}", place.lon))
    }
}

pub fn fetch_all(place: &Place) -> Result<OpenMeteoData, String> {
    let (lat, lon) = coord_strings(place);

    // 11 forecast days ensures a full 10 days remain even late at night in local time
    let forecast_url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}\
         &hourly=temperature_2m,apparent_temperature,dew_point_2m,precipitation_probability,precipitation,snowfall,weather_code,cloud_cover,pressure_msl,wind_speed_10m,wind_gusts_10m,wind_direction_10m,uv_index,is_day\
         &minutely_15=precipitation,snowfall,temperature_2m,weather_code\
         &daily=sunrise,sunset\
         &forecast_days=11&forecast_minutely_15=24&timezone=auto&timeformat=unixtime"
    );
    let ensemble_url = format!(
        "https://ensemble-api.open-meteo.com/v1/ensemble?latitude={lat}&longitude={lon}\
         &hourly=temperature_2m,precipitation&models=gfs_seamless&forecast_days=11&timezone=auto&timeformat=unixtime"
    );
    let aqi_url = format!(
        "https://air-quality-api.open-meteo.com/v1/air-quality?latitude={lat}&longitude={lon}\
         &hourly=us_aqi,pm2_5&forecast_days=5&timezone=auto&timeformat=unixtime"
    );

    // Run Forecast, Ensemble, and AQI concurrently (#11)
    let (forecast_res, ens_val, aq_val) = std::thread::scope(|s| {
        let f_handle = s.spawn(|| fetch_json(&forecast_url));
        let e_handle = s.spawn(|| fetch_json(&ensemble_url).ok());
        let a_handle = s.spawn(|| fetch_json(&aqi_url).ok());
        (
            f_handle
                .join()
                .unwrap_or_else(|_| Err("forecast thread panicked".into())),
            e_handle.join().ok().flatten(),
            a_handle.join().ok().flatten(),
        )
    });

    let forecast = forecast_res?;
    let utc_offset_sec = forecast["utc_offset_seconds"].as_i64().unwrap_or(0) as i32;
    let mut hours = parse_hourly(&forecast)?;
    if hours.is_empty() {
        return Err("open-meteo returned no valid forecast hours".into());
    }
    let minutely_15 = parse_minutely_15(&forecast, &hours);
    let sun_events = parse_sun_events(&forecast);

    let (has_ensemble, ensemble_members) = match ens_val {
        Some(ens) => apply_ensemble(&mut hours, &ens),
        None => {
            apply_fallback_spread(&mut hours, now_unix());
            (false, 0)
        }
    };

    // Recompute precipitation kind AFTER ensemble merge so cold hollow-only hours are Snow (#1)
    for slot in &mut hours {
        slot.precip_kind = classify_precip_kind(
            slot.weather_code.unwrap_or(0),
            slot.temp_c,
            slot.snow_cm,
            slot.precip_mm,
            slot.precip_p90_mm,
        );
    }

    let has_aqi = match aq_val {
        Some(aq) => apply_aqi(&mut hours, &aq),
        None => false,
    };

    Ok(OpenMeteoData {
        utc_offset_sec,
        hours,
        minutely_15,
        sun_events,
        has_ensemble,
        ensemble_members,
        has_aqi,
    })
}

fn fetch_json(url: &str) -> Result<Value, String> {
    let body = http_agent()
        .get(url)
        .call()
        .map_err(|e| friendly_http_error(&e))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("read error: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("invalid json: {e}"))
}

pub fn friendly_http_error(err: &ureq::Error) -> String {
    match err {
        ureq::Error::Timeout(_) => "Request timed out".into(),
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => "No internet connection".into(),
        ureq::Error::StatusCode(code) => format!("Weather service HTTP {code}"),
        _ => "Weather service unavailable".into(),
    }
}

fn opt_f64(obj: &Value, key: &str, idx: usize) -> Option<f64> {
    obj.get(key)?.as_array()?.get(idx)?.as_f64()
}

fn opt_i64(obj: &Value, key: &str, idx: usize) -> Option<i64> {
    let v = obj.get(key)?.as_array()?.get(idx)?;
    v.as_i64().or_else(|| v.as_f64().map(|f| f.round() as i64))
}

pub fn parse_hourly(root: &Value) -> Result<Vec<HourSlot>, String> {
    let hourly = root.get("hourly").ok_or("missing hourly object")?;
    let times = hourly
        .get("time")
        .and_then(|v| v.as_array())
        .ok_or("missing hourly.time")?;

    let n = times.len();
    let mut out = Vec::with_capacity(n);
    for (i, tval) in times.iter().enumerate() {
        let Some(ts) = tval.as_i64().or_else(|| tval.as_f64().map(|f| f as i64)) else {
            continue;
        };
        // Skip slots with missing temperature rather than inventing 0°C (#2)
        let Some(temp_c) = opt_f64(hourly, "temperature_2m", i) else {
            continue;
        };

        // Precipitation at index i+1 is the sum over [ts_i, ts_{i+1}), so the last hour has none and
        // is left out
        let p_idx = i + 1;
        if p_idx == n {
            break;
        }
        let precip = opt_f64(hourly, "precipitation", p_idx);
        let precip_mm = precip.unwrap_or(0.0).max(0.0);
        let snow_cm = opt_f64(hourly, "snowfall", p_idx).unwrap_or(0.0).max(0.0);
        let weather_code = interval_code(hourly, i);
        let precip_kind =
            classify_precip_kind(weather_code.unwrap_or(0), temp_c, snow_cm, precip_mm, precip_mm);

        out.push(HourSlot {
            ts,
            temp_c,
            temp_p10_c: temp_c - 0.8,
            temp_p25_c: temp_c - 0.4,
            temp_p75_c: temp_c + 0.4,
            temp_p90_c: temp_c + 0.8,
            feels_c: opt_f64(hourly, "apparent_temperature", i),
            dew_point_c: opt_f64(hourly, "dew_point_2m", i),
            precip_mm,
            precip_known: precip.is_some(),
            precip_p90_mm: precip_mm,
            precip_prob: opt_i64(hourly, "precipitation_probability", p_idx)
                .unwrap_or(0)
                .clamp(0, 100) as u8,
            snow_cm,
            precip_kind,
            wind_kmh: opt_f64(hourly, "wind_speed_10m", i).map(|v| v.max(0.0)),
            gust_kmh: opt_f64(hourly, "wind_gusts_10m", i).map(|v| v.max(0.0)),
            wind_deg: opt_i64(hourly, "wind_direction_10m", i).map(|d| d.rem_euclid(360) as u16),
            // Only shades the strip, so an unknown sky is drawn flat
            cloud_pct: opt_i64(hourly, "cloud_cover", i).unwrap_or(100).clamp(0, 100) as u8,
            is_day: opt_i64(hourly, "is_day", i).unwrap_or(1) != 0,
            weather_code,
            pressure_hpa: opt_f64(hourly, "pressure_msl", i),
            uv_index: opt_f64(hourly, "uv_index", i).map(|v| v.max(0.0)),
            aqi_us: None,
            pm25: None,
            spread_estimated: true,
        });
    }
    Ok(out)
}

/// The weather code for the hour starting at index `i`. Rain, snow, and freezing codes describe the hour
/// before their timestamp, like the accumulations; sky codes describe the moment itself.
fn interval_code(hourly: &Value, i: usize) -> Option<u8> {
    let at = |i| opt_i64(hourly, "weather_code", i).map(|c| c.clamp(0, 99) as u8);
    match (at(i), at(i + 1)) {
        (Some(now), Some(next)) if now >= 51 || next >= 51 => Some(next),
        (now, next) => now.or(next),
    }
}

/// Slots without a precipitation value are left out rather than shown as dry.
fn parse_minutely_15(root: &Value, hours: &[HourSlot]) -> Vec<Min15Slot> {
    let Some(m15) = root.get("minutely_15") else {
        return Vec::new();
    };
    let Some(times) = m15.get("time").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let n = times.len();
    let mut out = Vec::with_capacity(n);
    for (i, tval) in times.iter().enumerate() {
        let Some(ts) = tval.as_i64() else { continue };
        // The value for [ts, ts + 15 min) is stored at the next index. As a rate in mm/h.
        let p_idx = i + 1;
        let Some(precip) = opt_f64(m15, "precipitation", p_idx) else {
            continue;
        };
        let precip_mm = precip.max(0.0) * 4.0;
        let snow_cm = opt_f64(m15, "snowfall", p_idx).unwrap_or(0.0).max(0.0);
        let hour = hours.iter().find(|h| h.ts <= ts && ts < h.ts + 3600);
        let Some(temp_c) = opt_f64(m15, "temperature_2m", i).or(hour.map(|h| h.temp_c)) else {
            continue;
        };
        let code = opt_i64(m15, "weather_code", p_idx).unwrap_or(0).clamp(0, 99) as u8;
        let precip_kind = if precip_mm < 0.05 {
            PrecipKind::None
        } else {
            // Water and snow for the same 15 minutes
            classify_precip_kind(code, temp_c, snow_cm, precip, precip_mm)
        };
        out.push(Min15Slot {
            ts,
            precip_mm,
            precip_kind,
        });
    }
    out
}

fn parse_sun_events(root: &Value) -> Vec<SunEvent> {
    let Some(daily) = root.get("daily") else {
        return Vec::new();
    };
    let mut events = Vec::new();
    for (key, is_rise) in [("sunrise", true), ("sunset", false)] {
        if let Some(arr) = daily.get(key).and_then(|v| v.as_array()) {
            for v in arr {
                if let Some(ts) = v.as_i64() {
                    events.push(SunEvent { ts, is_rise });
                } else if let Some(s) = v.as_str()
                    && let Some(ts) = parse_iso8601(s, 0)
                {
                    events.push(SunEvent { ts, is_rise });
                }
            }
        }
    }
    events.sort_by_key(|e| e.ts);
    events
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    let frac = pos - lo as f64;
    sorted[lo] * (1.0 - frac) + sorted[hi] * frac
}

/// Applies real ensemble spread (control run + perturbed members) to matching hours.
/// Returns `(has_ensemble, member_count)`, the count being the fewest runs behind any matched hour. Hours
/// without runs get a guessed spread and are marked `spread_estimated`.
pub fn apply_ensemble(hours: &mut [HourSlot], ens: &Value) -> (bool, u16) {
    let now = now_unix();
    let Some(hourly) = ens.get("hourly").and_then(|v| v.as_object()) else {
        apply_fallback_spread(hours, now);
        return (false, 0);
    };
    let Some(times) = hourly.get("time").and_then(|v| v.as_array()) else {
        apply_fallback_spread(hours, now);
        return (false, 0);
    };

    // Include control run (`temperature_2m`) plus all `_member*` runs so all 31 GFS runs count
    let temp_members: Vec<&Vec<Value>> = hourly
        .iter()
        .filter(|(k, _)| *k == "temperature_2m" || k.starts_with("temperature_2m_member"))
        .filter_map(|(_, v)| v.as_array())
        .collect();
    let precip_members: Vec<&Vec<Value>> = hourly
        .iter()
        .filter(|(k, _)| *k == "precipitation" || k.starts_with("precipitation_member"))
        .filter_map(|(_, v)| v.as_array())
        .collect();

    if temp_members.len() < 4 {
        apply_fallback_spread(hours, now);
        return (false, 0);
    }

    let mut ts_to_idx = HashMap::with_capacity(times.len());
    for (i, t) in times.iter().enumerate() {
        if let Some(ts) = t.as_i64() {
            ts_to_idx.insert(ts, i);
        }
    }

    let mut buf = Vec::with_capacity(temp_members.len());
    let mut pbuf = Vec::with_capacity(precip_members.len());
    let mut fewest = usize::MAX;

    for slot in hours.iter_mut() {
        if let Some(&idx) = ts_to_idx.get(&slot.ts) {
            buf.clear();
            for m in &temp_members {
                if let Some(val) = m.get(idx).and_then(|v| v.as_f64()) {
                    buf.push(val);
                }
            }
            if buf.len() >= 4 {
                fewest = fewest.min(buf.len());
                slot.spread_estimated = false;
                buf.sort_by(|a, b| a.total_cmp(b));
                let p50 = quantile(&buf, 0.50);
                // Bias-center ensemble spread fully on deterministic temp_c so p10 <= temp_c <= p90 ALWAYS holds (C7)
                let shift = slot.temp_c - p50;
                slot.temp_p10_c = (quantile(&buf, 0.10) + shift).min(slot.temp_c);
                slot.temp_p25_c = (quantile(&buf, 0.25) + shift).min(slot.temp_c);
                slot.temp_p75_c = (quantile(&buf, 0.75) + shift).max(slot.temp_c);
                slot.temp_p90_c = (quantile(&buf, 0.90) + shift).max(slot.temp_c);
            } else {
                apply_fallback_slot(slot, now);
            }

            if precip_members.len() >= 4 {
                // The next index holds this hour's sum. Past the end there is none.
                let p_idx = idx + 1;
                pbuf.clear();
                for m in &precip_members {
                    if let Some(val) = m.get(p_idx).and_then(|v| v.as_f64()) {
                        pbuf.push(val.max(0.0));
                    }
                }
                if pbuf.len() >= 4 {
                    pbuf.sort_by(|a, b| a.total_cmp(b));
                    slot.precip_p90_mm = quantile(&pbuf, 0.90).max(slot.precip_mm);
                }
            }
        } else {
            // Unmatched trailing hour gets honest fallback spread instead of tight ±0.8° placeholder (C8)
            apply_fallback_slot(slot, now);
        }
    }

    if fewest < usize::MAX {
        (true, fewest as u16)
    } else {
        (false, 0)
    }
}

fn apply_fallback_slot(h: &mut HourSlot, now: i64) {
    h.spread_estimated = true;
    let lead_days = ((h.ts - now).max(0) as f64) / 86_400.0;
    let half_80 = 0.7 + lead_days * 0.55;
    let half_50 = half_80 * 0.52;
    h.temp_p10_c = h.temp_c - half_80;
    h.temp_p25_c = h.temp_c - half_50;
    h.temp_p75_c = h.temp_c + half_50;
    h.temp_p90_c = h.temp_c + half_80;
    h.precip_p90_mm = if h.precip_mm > 0.05 {
        h.precip_mm * (1.35 + lead_days * 0.08)
    } else if h.precip_prob >= 25 {
        0.6
    } else {
        0.0
    };
}

fn apply_fallback_spread(hours: &mut [HourSlot], now: i64) {
    for h in hours.iter_mut() {
        apply_fallback_slot(h, now);
    }
}

fn apply_aqi(hours: &mut [HourSlot], aq: &Value) -> bool {
    let Some(hourly) = aq.get("hourly") else {
        return false;
    };
    let Some(times) = hourly.get("time").and_then(|v| v.as_array()) else {
        return false;
    };
    let mut map = HashMap::with_capacity(times.len());
    for (i, t) in times.iter().enumerate() {
        if let Some(ts) = t.as_i64() {
            let aqi = opt_f64(hourly, "us_aqi", i).map(|v| v.round().clamp(0.0, 500.0) as u16);
            let pm25 = opt_f64(hourly, "pm2_5", i);
            map.insert(ts, (aqi, pm25));
        }
    }
    let mut any = false;
    for slot in hours.iter_mut() {
        if let Some(&(aqi, pm25)) = map.get(&slot.ts) {
            slot.aqi_us = aqi;
            slot.pm25 = pm25;
            if aqi.is_some() {
                any = true;
            }
        }
    }
    any
}

pub fn search_places(query: &str) -> Result<Vec<Place>, String> {
    let trimmed = query.trim();
    if trimmed.len() < 2 {
        return Ok(Vec::new());
    }
    let encoded: String = trimmed
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={encoded}&count=8&language=en&format=json"
    );
    let val = fetch_json(&url)?;

    let mut out = Vec::new();
    if let Some(results) = val.get("results").and_then(|v| v.as_array()) {
        for r in results {
            let Some(name) = r.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(lat) = r.get("latitude").and_then(|v| v.as_f64()) else {
                continue;
            };
            let Some(lon) = r.get("longitude").and_then(|v| v.as_f64()) else {
                continue;
            };
            let admin1 = r.get("admin1").and_then(|v| v.as_str()).unwrap_or("");
            let country_code = r.get("country_code").and_then(|v| v.as_str()).unwrap_or("");
            let region = if country_code == "US" && !admin1.is_empty() {
                us_state_abbr(admin1).unwrap_or(admin1).to_string()
            } else if !admin1.is_empty() && !country_code.is_empty() {
                format!("{admin1}, {country_code}")
            } else {
                country_code.to_string()
            };
            let elev = r
                .get("elevation")
                .and_then(|v| v.as_f64())
                .map(|m| (m * 3.28084).round() as i32);
            let id = format!("{}-{:.3}-{:.3}", name.to_lowercase().replace(' ', "-"), lat, lon);
            out.push(Place {
                id,
                name: name.to_string(),
                region,
                lat,
                lon,
                elevation_ft: elev,
                is_gps: false,
                country: (!country_code.is_empty()).then(|| country_code.to_string()),
            });
        }
    }
    Ok(out)
}

fn us_state_abbr(name: &str) -> Option<&'static str> {
    Some(match name {
        "Alabama" => "AL",
        "Alaska" => "AK",
        "Arizona" => "AZ",
        "Arkansas" => "AR",
        "California" => "CA",
        "Colorado" => "CO",
        "Connecticut" => "CT",
        "Delaware" => "DE",
        "Florida" => "FL",
        "Georgia" => "GA",
        "Hawaii" => "HI",
        "Idaho" => "ID",
        "Illinois" => "IL",
        "Indiana" => "IN",
        "Iowa" => "IA",
        "Kansas" => "KS",
        "Kentucky" => "KY",
        "Louisiana" => "LA",
        "Maine" => "ME",
        "Maryland" => "MD",
        "Massachusetts" => "MA",
        "Michigan" => "MI",
        "Minnesota" => "MN",
        "Mississippi" => "MS",
        "Missouri" => "MO",
        "Montana" => "MT",
        "Nebraska" => "NE",
        "Nevada" => "NV",
        "New Hampshire" => "NH",
        "New Jersey" => "NJ",
        "New Mexico" => "NM",
        "New York" => "NY",
        "North Carolina" => "NC",
        "North Dakota" => "ND",
        "Ohio" => "OH",
        "Oklahoma" => "OK",
        "Oregon" => "OR",
        "Pennsylvania" => "PA",
        "Rhode Island" => "RI",
        "South Carolina" => "SC",
        "South Dakota" => "SD",
        "Tennessee" => "TN",
        "Texas" => "TX",
        "Utah" => "UT",
        "Vermont" => "VT",
        "Virginia" => "VA",
        "Washington" => "WA",
        "West Virginia" => "WV",
        "Wisconsin" => "WI",
        "Wyoming" => "WY",
        "District of Columbia" => "DC",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantile_interpolates_cleanly() {
        let v = [10.0, 20.0, 30.0, 40.0, 50.0];
        assert!((quantile(&v, 0.5) - 30.0).abs() < 1e-6);
        assert!((quantile(&v, 0.25) - 20.0).abs() < 1e-6);
    }

    #[test]
    fn phase_follows_the_hour_the_precipitation_fell_in() {
        // Rain, then freezing rain, then snow. Each total and code is stamped at the end of its hour.
        let forecast: Value = serde_json::json!({
            "hourly": {
                "time": [0, 3600, 7200, 10800],
                "temperature_2m": [2.0, 0.4, -0.5, -2.0],
                "precipitation": [0.0, 1.0, 1.0, 1.4],
                "snowfall": [0.0, 0.0, 0.0, 0.98],
                "weather_code": [3, 61, 66, 73]
            },
            "minutely_15": {
                "time": [0, 900, 1800],
                "precipitation": [0.0, 0.5, null],
                "weather_code": [3, 61, 61]
            }
        });
        let hours = parse_hourly(&forecast).unwrap();
        let kinds: Vec<_> = hours.iter().map(|h| h.precip_kind).collect();
        assert_eq!(kinds, [PrecipKind::Rain, PrecipKind::Freezing, PrecipKind::Snow]);
        let m15 = parse_minutely_15(&forecast, &hours);
        assert_eq!(m15.len(), 1);
        assert_eq!((m15[0].precip_mm, m15[0].precip_kind), (2.0, PrecipKind::Rain));
    }

    #[test]
    fn dry_forecast_with_wet_runs_stays_dry_with_a_chance() {
        let mut hours = parse_hourly(&serde_json::json!({"hourly": {
            "time": [0, 3600], "temperature_2m": [5.0, 5.0], "precipitation": [0.0, 0.0]
        }}))
        .unwrap();
        let mut ens = serde_json::json!({"hourly": {"time": [0, 3600]}});
        for m in 1..=5 {
            ens["hourly"][format!("temperature_2m_member{m:02}")] = serde_json::json!([5.0, 5.0]);
            ens["hourly"][format!("precipitation_member{m:02}")] = serde_json::json!([0.0, 2.0]);
        }
        apply_ensemble(&mut hours, &ens);
        assert_eq!((hours[0].precip_mm, hours[0].precip_p90_mm), (0.0, 2.0));
    }

    #[test]
    fn skips_null_temperature_and_keeps_line_inside_band() {
        let forecast: Value = serde_json::json!({
            "hourly": {
                "time": [1000, 4600, 8200, 11800],
                "temperature_2m": [2.1, null, 4.0, 5.0],
                "precipitation": [0.0, 1.5, 0.0, null],
                "snowfall": [0.0, 0.0, 0.0, 0.0],
                "weather_code": [3, 61, 1, 2],
                "cloud_cover": [80, 90, 20, 10],
                "is_day": [1, 1, 0, 0],
                "wind_speed_10m": [10.0, 12.0, null, 9.0],
                "wind_gusts_10m": [18.0, 20.0, 14.0, 15.0],
                "wind_direction_10m": [200.0, 210.0, 220.0, 230.0]
            }
        });
        let mut hours = parse_hourly(&forecast).unwrap();
        assert_eq!(hours.len(), 2); // no temperature, and a last hour with no total yet
        assert!((hours[0].precip_mm - 1.5).abs() < 1e-6); // shifted preceding-hour accumulation

        // Left out means unknown, not dry, calm, or a made-up dew point
        assert_eq!(
            (hours[1].wind_kmh, hours[1].dew_point_c, hours[1].precip_known),
            (None, None, false)
        );
        assert_eq!(hours[0].weather_code, Some(61)); // the code for the rain that falls in this hour

        let ens: Value = serde_json::json!({
            "hourly": {
                "time": [1000],
                "temperature_2m": [0.9],
                "temperature_2m_member01": [0.7],
                "temperature_2m_member02": [1.0],
                "temperature_2m_member03": [1.2],
                "temperature_2m_member04": [1.4]
            }
        });
        let (has_ens, members) = apply_ensemble(&mut hours, &ens);
        assert!(has_ens);
        assert_eq!(members, 5); // control + 4 perturbed
        assert!(!hours[0].spread_estimated && hours[1].spread_estimated);
        // C7 invariant: forecast line is ALWAYS inside its own 80% and 50% bands
        assert!(hours[0].temp_p10_c <= hours[0].temp_c && hours[0].temp_c <= hours[0].temp_p90_c);
        assert!(hours[0].temp_p25_c <= hours[0].temp_c && hours[0].temp_c <= hours[0].temp_p75_c);
    }
}
