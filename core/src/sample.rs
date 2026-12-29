//! Deterministic Spokane, WA fixtures for unit tests and headless Phosh screenshot checks.
use crate::model::{
    Alert, AlertSeverity, HourSlot, Min15Slot, Observation, Place, PrecipKind, SunEvent, WeatherBundle,
};
use crate::time::parse_iso8601;

pub const SAMPLE_NOW_STR: &str = "2026-12-26T14:10:00-08:00";

pub fn sample_now() -> i64 {
    parse_iso8601(SAMPLE_NOW_STR, -8 * 3600).unwrap()
}

pub fn by_name(name: &str) -> WeatherBundle {
    match name {
        "storm" => spokane_storm(),
        "smoke" => spokane_smoke(),
        "clear" => spokane_clear(),
        "offline" => spokane_offline(),
        _ => spokane_snow(),
    }
}

/// Self-consistent winter Spokane scenario: KGEG 33°F, line starts at 33°F and drops below 32°F
/// as snow starts in ~15 min, with uncertain hollow-only snow later and 2 active NWS alerts.
pub fn spokane_snow() -> WeatherBundle {
    let now = sample_now();
    let base_hour = now - (now % 3600);
    let offset = -8 * 3600;
    let mut hours = Vec::with_capacity(242);

    for i in 0..242usize {
        let ts = base_hour + (i as i64) * 3600;
        let hr = ((14 + i) % 24) as u8;
        let day = (i / 24) as f64;
        // Start cleanly at 0.5°C (~33°F) at i=0, dipping below freezing by 15:00
        let diurnal = 2.6 * ((hr as f64 - 14.0) * std::f64::consts::PI / 12.0).cos();
        let trend = -0.35 * day + 2.0 * (day * 0.7).sin();
        let temp_c = (-2.1 + diurnal + trend).clamp(-12.0, 6.0);
        let spread = 0.5 + (i as f64 / 48.0).powf(1.15) * 1.4;

        let precip_mm = if (1..=6).contains(&i) {
            [0.0, 0.9, 1.8, 2.6, 2.2, 1.3, 0.5][i]
        } else if (30..=38).contains(&i) {
            1.4 * (((i - 30) as f64 / 8.0) * std::f64::consts::PI).sin()
        } else if i % 53 < 5 && i > 70 {
            0.7
        } else {
            0.0
        };
        let precip_p90_mm = if precip_mm > 0.05 {
            precip_mm * (1.55 + day * 0.08)
        } else if (18..=24).contains(&i) || (80..=92).contains(&i) {
            1.1 // hollow-only uncertain snow
        } else {
            0.0
        };
        let kind = if precip_mm > 0.05 || precip_p90_mm > 0.05 {
            if temp_c <= 0.6 {
                PrecipKind::Snow
            } else {
                PrecipKind::Rain
            }
        } else {
            PrecipKind::None
        };
        let precip_prob = if precip_mm >= 1.5 {
            85
        } else if precip_mm >= 0.3 {
            65
        } else if precip_p90_mm > 0.4 {
            35
        } else {
            10
        };
        let cloud_pct = if precip_mm > 0.1 || precip_p90_mm > 0.5 {
            92
        } else if (8..=16).contains(&i) {
            65
        } else {
            28
        };
        let is_day = (8..=16).contains(&hr);
        let weather_code = if precip_mm >= 2.0 {
            if kind == PrecipKind::Snow { 73 } else { 63 }
        } else if precip_mm >= 0.2 {
            if kind == PrecipKind::Snow { 71 } else { 61 }
        } else if cloud_pct > 80 {
            3
        } else if cloud_pct > 45 {
            2
        } else {
            0
        };
        let wind_kmh = 13.0
            + if (1..=8).contains(&i) {
                14.0
            } else {
                5.0 * (i as f64 * 0.25).sin().abs()
            };
        let gust_kmh = wind_kmh * 1.55;
        let pressure_hpa = 1009.0 - 4.5 * ((i as f64) * 0.14).sin() + day * 0.8;

        hours.push(HourSlot {
            ts,
            temp_c,
            temp_p10_c: temp_c - spread * 1.25,
            temp_p25_c: temp_c - spread * 0.65,
            temp_p75_c: temp_c + spread * 0.65,
            temp_p90_c: temp_c + spread * 1.25,
            feels_c: Some(temp_c - 3.2),
            dew_point_c: Some(temp_c - 1.8),
            precip_mm,
            precip_known: true,
            precip_p90_mm,
            precip_prob,
            snow_cm: if kind == PrecipKind::Snow {
                precip_mm * 0.9
            } else {
                0.0
            },
            precip_kind: kind,
            wind_kmh: Some(wind_kmh),
            gust_kmh: Some(gust_kmh),
            wind_deg: Some(215),
            cloud_pct,
            is_day,
            weather_code: Some(weather_code),
            pressure_hpa: Some(pressure_hpa),
            uv_index: Some(if is_day {
                (1.8 * (1.0 - cloud_pct as f64 / 130.0)).max(0.2)
            } else {
                0.0
            }),
            aqi_us: Some(26),
            pm25: Some(6.2),
            spread_estimated: false,
        });
    }

    let minutely_15 = vec![
        Min15Slot {
            ts: now,
            precip_mm: 0.0,
            precip_kind: PrecipKind::None,
        },
        Min15Slot {
            ts: now + 900,
            precip_mm: 0.35,
            precip_kind: PrecipKind::Snow,
        },
        Min15Slot {
            ts: now + 1800,
            precip_mm: 0.85,
            precip_kind: PrecipKind::Snow,
        },
        Min15Slot {
            ts: now + 2700,
            precip_mm: 1.50,
            precip_kind: PrecipKind::Snow,
        },
        Min15Slot {
            ts: now + 3600,
            precip_mm: 2.00,
            precip_kind: PrecipKind::Snow,
        },
        Min15Slot {
            ts: now + 4500,
            precip_mm: 2.30,
            precip_kind: PrecipKind::Snow,
        },
    ];

    let mut sun_events = Vec::new();
    for d in 0..11 {
        let day_start = base_hour - 14 * 3600 + d * 86_400;
        sun_events.push(SunEvent {
            ts: day_start + 7 * 3600 + 39 * 60,
            is_rise: true,
        });
        sun_events.push(SunEvent {
            ts: day_start + 16 * 3600 + 8 * 60,
            is_rise: false,
        });
    }

    WeatherBundle {
        place: Place::spokane(),
        utc_offset_sec: offset,
        fetched_at: now - 240,
        model_summary: "NWS KGEG + Open-Meteo GFS (31 runs, bias-centred) + AQI".into(),
        has_ensemble: true,
        ensemble_members: 31,
        alerts_checked_at: Some(now - 240),
        alerts_ok: true,
        obs_ok: true,
        observation: Some(Observation {
            temp_c: 0.5,
            feels_like_c: Some(-2.7),
            station_id: "KGEG".into(),
            station_name: "Spokane International Airport".into(),
            observed_at: now - 300,
            condition: "Overcast".into(),
        }),
        minutely_15,
        hours,
        sun_events,
        alerts: vec![
            Alert {
                id: "urn:oid:spokane.winter.1".into(),
                event: "Winter Weather Advisory".into(),
                headline: "Winter Weather Advisory issued December 26 at 5:12AM PST until December 26 at 10:00PM PST by NWS Spokane WA".into(),
                description: "* WHAT...Snow expected. Total snow accumulations of 2 to 4 inches. Winds gusting as high as 30 mph.\n\n* WHERE...Spokane Valley and the West Plains.\n\n* WHEN...From 3 PM this afternoon to 10 PM PST this evening.\n\n* IMPACTS...Plan on slippery road conditions. The hazardous conditions could impact the evening commute.".into(),
                instruction: Some("Slow down and use caution while traveling. Expect slick bridges and reduced visibility after sunset.".into()),
                severity: AlertSeverity::Moderate,
                onset: base_hour + 3600,
                ends: Some(base_hour + 8 * 3600),
                message_expires: base_hour + 8 * 3600,
                area: "Spokane Area, WA".into(),
                references: Vec::new(),
            },
            Alert {
                id: "urn:oid:spokane.hydro.2".into(),
                event: "Hydrologic Outlook".into(),
                headline: "River rises possible along Spokane River".into(),
                description: "Mid-week warming and snowmelt may cause minor rises on local creeks.".into(),
                instruction: None,
                severity: AlertSeverity::Minor,
                onset: base_hour + 12 * 3600,
                ends: None,
                message_expires: base_hour + 48 * 3600,
                area: "Spokane County, WA".into(),
                references: Vec::new(),
            },
        ],
    }
}

/// High-wind Pacific rain front crossing Spokane (47°F, feels 40°F, Rain — self-consistent).
pub fn spokane_storm() -> WeatherBundle {
    let mut b = spokane_snow();
    for (i, h) in b.hours.iter_mut().enumerate() {
        h.temp_c += 7.8;
        h.temp_p10_c += 7.8;
        h.temp_p25_c += 7.8;
        h.temp_p75_c += 7.8;
        h.temp_p90_c += 7.8;
        h.feels_c = Some(h.temp_c - 3.6);
        h.dew_point_c = Some(h.temp_c - 1.4);
        if i < 10 {
            let wind = 36.0 + (i as f64 * 0.6).sin().abs() * 18.0;
            h.wind_kmh = Some(wind);
            h.gust_kmh = Some(wind * 1.55);
            h.precip_mm = 3.2 + (i as f64 * 0.5).sin().abs() * 2.4;
            h.precip_p90_mm = h.precip_mm * 1.4;
            h.precip_kind = PrecipKind::Rain;
            h.weather_code = Some(63);
            h.pressure_hpa = Some(996.0 - (i as f64) * 0.7);
        } else if h.precip_kind == PrecipKind::Snow {
            h.precip_kind = PrecipKind::Rain;
        }
    }
    for m in &mut b.minutely_15 {
        if m.precip_mm > 0.05 {
            m.precip_kind = PrecipKind::Rain;
        }
    }
    if let Some(obs) = b.observation.as_mut() {
        obs.temp_c = 8.3;
        obs.feels_like_c = Some(4.6);
        obs.condition = "Windy, rain".into();
    }
    b.alerts.truncate(1);
    b.alerts[0].event = "Wind Advisory".into();
    b.alerts[0].headline = "Wind Advisory: SW gusts to 48 mph until 21:00 PST".into();
    b.alerts[0].severity = AlertSeverity::Severe;
    b
}

/// Late-summer Spokane wildfire smoke scenario: warm, dry, elevated AQI 158, summer sunset 20:35.
pub fn spokane_smoke() -> WeatherBundle {
    let mut b = spokane_snow();
    let now = sample_now();
    let base_hour = now - (now % 3600);
    b.minutely_15.clear();
    for (i, h) in b.hours.iter_mut().enumerate() {
        let hr = ((14 + i) % 24) as u8;
        let diurnal = 6.5 * ((hr as f64 - 15.0) * std::f64::consts::PI / 12.0).cos();
        let t = 24.5 + diurnal;
        let sp = 0.7 + (i as f64 / 48.0) * 1.6;
        h.temp_c = t;
        h.temp_p10_c = t - sp * 1.2;
        h.temp_p25_c = t - sp * 0.6;
        h.temp_p75_c = t + sp * 0.6;
        h.temp_p90_c = t + sp * 1.2;
        h.feels_c = Some(t - 0.5);
        h.dew_point_c = Some(7.0);
        h.precip_mm = 0.0;
        h.precip_p90_mm = 0.0;
        h.precip_prob = 5;
        h.precip_kind = PrecipKind::None;
        h.cloud_pct = 35;
        h.weather_code = Some(1);
        h.is_day = (6..=20).contains(&hr);
        h.uv_index = Some(if h.is_day { 6.2 } else { 0.0 });
        h.wind_kmh = Some(9.0);
        h.gust_kmh = Some(15.0);
        h.pressure_hpa = Some(1016.0);
        let aqi = if i < 18 {
            158u16.saturating_sub((i * 3) as u16)
        } else {
            78
        };
        h.aqi_us = Some(aqi);
        h.pm25 = Some((aqi as f64) * 0.42);
    }
    b.sun_events.clear();
    for d in 0..11 {
        let day_start = base_hour - 14 * 3600 + d * 86_400;
        b.sun_events.push(SunEvent {
            ts: day_start + 5 * 3600 + 18 * 60,
            is_rise: true,
        });
        b.sun_events.push(SunEvent {
            ts: day_start + 20 * 3600 + 35 * 60,
            is_rise: false,
        });
    }
    if let Some(obs) = b.observation.as_mut() {
        obs.temp_c = 30.8;
        obs.feels_like_c = Some(30.0);
        obs.condition = "Smoke haze".into();
    }
    b.alerts = vec![Alert {
        id: "urn:oid:spokane.aqi.1".into(),
        event: "Air Quality Alert".into(),
        headline: "Air Quality Alert for Spokane County due to wildfire smoke".into(),
        description: "Wildfire smoke from regional fires is causing unhealthy air quality across Spokane."
            .into(),
        instruction: Some("Limit prolonged outdoor exertion and keep windows closed.".into()),
        severity: AlertSeverity::Moderate,
        onset: b.hours[0].ts,
        ends: Some(b.hours[18].ts),
        message_expires: b.hours[18].ts,
        area: "Spokane County, WA".into(),
        references: Vec::new(),
    }];
    b
}

pub fn spokane_clear() -> WeatherBundle {
    let mut b = spokane_smoke();
    b.alerts.clear();
    for h in &mut b.hours {
        h.temp_c -= 9.0;
        h.temp_p10_c -= 9.0;
        h.temp_p25_c -= 9.0;
        h.temp_p75_c -= 9.0;
        h.temp_p90_c -= 9.0;
        h.cloud_pct = 8;
        h.weather_code = Some(0);
        h.aqi_us = Some(22);
        h.pm25 = Some(4.8);
    }
    if let Some(obs) = b.observation.as_mut() {
        obs.temp_c = 21.8;
        obs.feels_like_c = Some(21.8);
        obs.condition = "Clear".into();
    }
    b
}

pub fn spokane_offline() -> WeatherBundle {
    let mut b = spokane_snow();
    b.fetched_at = sample_now() - 4 * 3600 - 15 * 60;
    b.alerts_ok = false;
    b.obs_ok = false;
    b.observation = None;
    b.minutely_15.clear();
    b
}
