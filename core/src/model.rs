//! Domain model and honest-reading helpers for Vane.
use crate::time::{format_clock, local_day_index, weekday_short};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub id: String,
    pub name: String,
    pub region: String,
    pub lat: f64,
    pub lon: f64,
    pub elevation_ft: Option<i32>,
    #[serde(default)]
    pub is_gps: bool,
    /// Two-letter country code from the place search. Unknown for GPS fixes and places saved by old versions.
    #[serde(default)]
    pub country: Option<String>,
}

impl Place {
    pub fn spokane() -> Self {
        Self {
            id: "spokane-wa".into(),
            name: "Spokane".into(),
            region: "WA".into(),
            lat: 47.6588,
            lon: -117.4260,
            elevation_ft: Some(1843),
            is_gps: false,
            country: Some("US".into()),
        }
    }

    pub fn display_title(&self) -> String {
        if self.region.is_empty() {
            self.name.clone()
        } else {
            format!("{}, {}", self.name, self.region)
        }
    }

    /// Cache key. Every GPS fix shares one id, so its rounded coordinates are part of the key and one
    /// town's weather is never read back for another.
    pub fn cache_key(&self) -> String {
        if self.is_gps {
            format!("gps:{:.2},{:.2}", self.lat, self.lon)
        } else {
            self.id.clone()
        }
    }

    /// Distance in km, good to about 1% at regional distances.
    pub fn distance_km(&self, other: &Place) -> f64 {
        let dlat = (self.lat - other.lat).to_radians();
        let dlon = (self.lon - other.lon).to_radians();
        let mid = ((self.lat + other.lat) * 0.5).to_radians();
        6371.0 * (dlon * mid.cos()).hypot(dlat)
    }

    /// Whether the US National Weather Service may cover this place. Without a country code this goes by
    /// rough bounds, which take in some of Canada and Mexico; NWS itself then says no.
    pub fn is_us(&self) -> bool {
        const NWS: [&str; 6] = ["US", "PR", "VI", "GU", "MP", "AS"];
        // Old versions saved the country at the end of the region, as in "Ontario, CA"
        let saved = self.region.rsplit_once(", ").map(|(_, c)| c);
        if let Some(c) = self.country.as_deref().or(saved.filter(|_| !self.is_gps)) {
            return NWS.contains(&c);
        }
        let conus = (24.4..=49.4).contains(&self.lat) && (-125.0..=-66.9).contains(&self.lon);
        let alaska = (51.2..=71.5).contains(&self.lat) && (-179.2..=-129.9).contains(&self.lon);
        let hawaii = (18.8..=22.3).contains(&self.lat) && (-160.3..=-154.7).contains(&self.lon);
        let pr_vi = (17.6..=18.6).contains(&self.lat) && (-67.4..=-64.5).contains(&self.lon);
        let guam = (13.1..=20.6).contains(&self.lat) && (144.5..=146.2).contains(&self.lon);
        let samoa = (-14.6..=-11.0).contains(&self.lat) && (-171.2..=-168.1).contains(&self.lon);
        conus || alaska || hawaii || pr_vi || guam || samoa
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Units {
    pub metric: bool,
}

impl Units {
    pub fn temp(self, c: f64) -> f64 {
        if self.metric { c } else { c * 9.0 / 5.0 + 32.0 }
    }

    pub fn temp_spread(self, dc: f64) -> f64 {
        if self.metric { dc } else { dc * 9.0 / 5.0 }
    }

    pub fn temp_unit(self) -> &'static str {
        if self.metric { "°C" } else { "°F" }
    }

    pub fn freezing_value(self) -> f64 {
        if self.metric { 0.0 } else { 32.0 }
    }

    pub fn wind(self, kmh: f64) -> f64 {
        if self.metric { kmh } else { kmh * 0.621_371 }
    }

    pub fn wind_unit(self) -> &'static str {
        if self.metric { "km/h" } else { "mph" }
    }

    pub fn precip_unit(self) -> &'static str {
        if self.metric { "mm/h" } else { "in/h" }
    }

    pub fn format_precip_rate(self, mm: f64) -> String {
        if mm < 0.05 {
            return "0".into();
        }
        if self.metric {
            if mm < 10.0 {
                format!("{mm:.1}")
            } else {
                format!("{mm:.0}")
            }
        } else {
            let inches = mm / 25.4;
            if inches < 0.01 {
                "<0.01".into()
            } else {
                format!("{inches:.2}")
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BandWidth {
    Narrow50,
    #[default]
    Wide80,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Span {
    #[default]
    Hours12,
    Days2,
    Days10,
}

impl Span {
    /// Number of hourly intervals (slice uses `hours() + 1` points so 12 h spans 12 full hours).
    pub fn hours(self) -> usize {
        match self {
            Self::Hours12 => 12,
            Self::Days2 => 48,
            Self::Days10 => 240,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hours12 => "12h",
            Self::Days2 => "2d",
            Self::Days10 => "10d",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Lane {
    #[default]
    Precip,
    Wind,
    Aqi,
    Uv,
    Pressure,
}

impl Lane {
    pub const ALL: [Lane; 5] = [Lane::Precip, Lane::Wind, Lane::Aqi, Lane::Uv, Lane::Pressure];

    pub fn title(self, units: Units) -> String {
        match self {
            Self::Precip => format!("Precip {}", units.precip_unit()),
            Self::Wind => format!("Wind {}", units.wind_unit()),
            Self::Aqi => "AQI".into(),
            Self::Uv => "UV".into(),
            Self::Pressure => "hPa".into(),
        }
    }

    pub fn short_title(self, units: Units) -> &'static str {
        match self {
            Self::Precip => {
                if units.metric {
                    "mm/h"
                } else {
                    "in/h"
                }
            }
            Self::Wind => units.wind_unit(),
            Self::Aqi => "AQI",
            Self::Uv => "UV",
            Self::Pressure => "hPa",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PrecipKind {
    #[default]
    None,
    Rain,
    Snow,
    Freezing,
    Mixed,
}

impl PrecipKind {
    pub fn noun(self) -> &'static str {
        match self {
            Self::Freezing => "Freezing rain",
            Self::Snow => "Snow",
            Self::Mixed => "Wintry mix",
            Self::Rain | Self::None => "Rain",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub temp_c: f64,
    pub feels_like_c: Option<f64>,
    pub station_id: String,
    pub station_name: String,
    pub observed_at: i64,
    pub condition: String,
}

impl Observation {
    /// True if observed within the last 90 minutes.
    pub fn is_fresh(&self, now_ts: i64) -> bool {
        let age = now_ts - self.observed_at;
        (-300..=5400).contains(&age)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HourSlot {
    pub ts: i64,
    pub temp_c: f64,
    pub temp_p10_c: f64,
    pub temp_p25_c: f64,
    pub temp_p75_c: f64,
    pub temp_p90_c: f64,
    /// This and the other `Option` readings are `None` when the provider left them out.
    pub feels_c: Option<f64>,
    pub dew_point_c: Option<f64>,
    /// Total from `ts` to one hour later. Zero with `precip_known` unset when the provider left it out.
    pub precip_mm: f64,
    #[serde(default = "default_true")]
    pub precip_known: bool,
    pub precip_p90_mm: f64,
    pub precip_prob: u8,
    pub snow_cm: f64,
    #[serde(default)]
    pub precip_kind: PrecipKind,
    pub wind_kmh: Option<f64>,
    pub gust_kmh: Option<f64>,
    pub wind_deg: Option<u16>,
    pub cloud_pct: u8,
    pub is_day: bool,
    pub weather_code: Option<u8>,
    pub pressure_hpa: Option<f64>,
    pub uv_index: Option<f64>,
    pub aqi_us: Option<u16>,
    pub pm25: Option<f64>,
    /// The temperature band is a guess from lead time, not measured from ensemble runs.
    #[serde(default)]
    pub spread_estimated: bool,
}

impl HourSlot {
    /// Dry, or not reported.
    fn may_be_dry(&self) -> bool {
        !self.precip_known || self.precip_mm < 0.1
    }

    pub fn temp_band_c(&self, band: BandWidth) -> (f64, f64) {
        match band {
            BandWidth::Narrow50 => (self.temp_p25_c, self.temp_p75_c),
            BandWidth::Wide80 => (self.temp_p10_c, self.temp_p90_c),
        }
    }

    pub fn condition_word(&self) -> &'static str {
        match self.weather_code {
            Some(code) => wmo_word(code, self.precip_kind),
            None => "Sky not reported",
        }
    }

    pub fn wind_cardinal(&self) -> Option<&'static str> {
        self.wind_deg.map(deg_to_cardinal)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Min15Slot {
    pub ts: i64,
    pub precip_mm: f64,
    #[serde(default)]
    pub precip_kind: PrecipKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SunEvent {
    pub ts: i64,
    pub is_rise: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum AlertSeverity {
    Minor = 1,
    Moderate = 2,
    Severe = 3,
    Extreme = 4,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Alert {
    pub id: String,
    pub event: String,
    pub headline: String,
    pub description: String,
    pub instruction: Option<String>,
    pub severity: AlertSeverity,
    pub onset: i64,
    /// Hazard end time (`None` when NWS sends `ends: null` -> "until further notice").
    pub ends: Option<i64>,
    /// Message expiration time (fallback pruning only, never shown as hazard end).
    pub message_expires: i64,
    pub area: String,
    #[serde(default)]
    pub references: Vec<String>,
}

impl Alert {
    /// What a person would act on. An `Update` with the same fingerprint and no higher severity is a
    /// repeat. Times and area are left out because NWS revises them in most routine updates.
    pub fn fingerprint(&self) -> String {
        format!("{}|{}", self.event, self.instruction.as_deref().unwrap_or(""))
    }

    /// The last second this alert is shown.
    pub fn last_valid(&self) -> i64 {
        self.ends.unwrap_or(self.message_expires)
    }

    pub fn is_expired(&self, now_ts: i64) -> bool {
        now_ts > self.last_valid()
    }

    pub fn is_active_at(&self, ts: i64) -> bool {
        if ts < self.onset {
            return false;
        }
        match self.ends {
            Some(e) => ts <= e,
            None => ts <= self.message_expires.max(self.onset + 12 * 3600),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeatherBundle {
    pub place: Place,
    pub utc_offset_sec: i32,
    pub fetched_at: i64,
    pub model_summary: String,
    #[serde(default)]
    pub has_ensemble: bool,
    #[serde(default)]
    pub ensemble_members: u16,
    #[serde(default)]
    pub alerts_checked_at: Option<i64>,
    #[serde(default = "default_true")]
    pub alerts_ok: bool,
    #[serde(default = "default_true")]
    pub obs_ok: bool,
    pub observation: Option<Observation>,
    pub minutely_15: Vec<Min15Slot>,
    pub hours: Vec<HourSlot>,
    pub sun_events: Vec<SunEvent>,
    pub alerts: Vec<Alert>,
}

fn default_true() -> bool {
    true
}

impl WeatherBundle {
    /// Replaces the alerts after a successful check at `checked_at`.
    pub fn set_alerts(&mut self, alerts: Vec<Alert>, checked_at: i64) {
        self.alerts = alerts;
        self.alerts_checked_at = Some(checked_at);
        self.alerts_ok = true;
    }

    pub fn is_stale(&self, now_ts: i64) -> bool {
        now_ts - self.fetched_at > 3600
    }

    /// True if every forecast hour in this cached bundle is already in the past.
    pub fn is_expired(&self, now_ts: i64) -> bool {
        self.hours.last().is_none_or(|last| last.ts + 3600 < now_ts)
    }

    /// Starts at the hour containing `now_ts`, because each slot's precipitation covers that whole hour.
    pub fn slice_for_span(&self, now_ts: i64, span: Span) -> &[HourSlot] {
        if self.hours.is_empty() {
            return &[];
        }
        let start = self
            .hours
            .iter()
            .position(|h| h.ts + 3600 > now_ts)
            .unwrap_or(self.hours.len().saturating_sub(1));
        let end = (start + span.hours() + 1).min(self.hours.len());
        &self.hours[start..end]
    }

    /// Forecast temperature and band at `now_ts`, between the hours on either side of it.
    pub fn temp_at(&self, now_ts: i64, band: BandWidth) -> Option<(f64, f64, f64)> {
        let i = self.hours.iter().position(|h| h.ts + 3600 > now_ts)?;
        let a = &self.hours[i];
        let (lo, hi) = a.temp_band_c(band);
        let Some(b) = self.hours.get(i + 1).filter(|b| b.ts == a.ts + 3600) else {
            return Some((a.temp_c, lo, hi));
        };
        let f = ((now_ts - a.ts) as f64 / 3600.0).clamp(0.0, 1.0);
        let mix = |x: f64, y: f64| x + (y - x) * f;
        let (b_lo, b_hi) = b.temp_band_c(band);
        Some((mix(a.temp_c, b.temp_c), mix(lo, b_lo), mix(hi, b_hi)))
    }

    /// Next 90 minutes of upcoming 15-minute precip slots. Suppressed when stale.
    pub fn imminent_precip(&self, now_ts: i64) -> Option<Vec<Min15Slot>> {
        if self.is_stale(now_ts) {
            return None;
        }
        let window: Vec<Min15Slot> = self
            .minutely_15
            .iter()
            .filter(|s| s.ts + 900 > now_ts && s.ts <= now_ts + 90 * 60)
            .take(6)
            .cloned()
            .collect();
        if window.iter().any(|s| s.precip_mm >= 0.08) {
            Some(window)
        } else {
            None
        }
    }

    /// Unexpired alerts sorted by (currently active first, severity desc, onset asc).
    pub fn valid_alerts(&self, now_ts: i64) -> Vec<&Alert> {
        let mut list: Vec<&Alert> = self.alerts.iter().filter(|a| !a.is_expired(now_ts)).collect();
        list.sort_by(|a, b| {
            let a_now = a.is_active_at(now_ts);
            let b_now = b.is_active_at(now_ts);
            b_now
                .cmp(&a_now)
                .then_with(|| b.severity.cmp(&a.severity))
                .then_with(|| a.onset.cmp(&b.onset))
        });
        list
    }

    /// Unexpired alerts in force at any time in the hour starting at `ts`.
    pub fn active_alerts_at(&self, ts: i64, now_ts: i64) -> Vec<&Alert> {
        self.alerts
            .iter()
            .filter(|a| !a.is_expired(now_ts) && a.is_active_at(ts.max(a.onset.min(ts + 3599))))
            .collect()
    }

    pub fn next_change_summary(&self, now_ts: i64, units: Units) -> String {
        if self.is_expired(now_ts) {
            return "Forecast expired — reconnect to refresh".into();
        }
        let slice = self.slice_for_span(now_ts, Span::Days2);
        if slice.is_empty() {
            return "No forecast loaded".into();
        }

        // 1. Imminent 15-min precipitation (only when fresh)
        if let Some(m15) = self.imminent_precip(now_ts) {
            let dominant = dominant_kind(m15.iter().filter(|s| s.precip_mm >= 0.08).map(|s| s.precip_kind));
            let kind = dominant.noun();
            let now_wet = m15.first().is_some_and(|s| s.precip_mm >= 0.08);
            if now_wet {
                return match slice.iter().skip(1).find(|h| h.may_be_dry()) {
                    Some(h) if h.precip_known => {
                        format!("{kind} easing around {}", format_clock(h.ts, self.utc_offset_sec))
                    }
                    Some(_) => format!("{kind} now, later hours not reported"),
                    None => format!("{kind} continuing through today"),
                };
            } else if let Some(first) = m15.iter().find(|s| s.precip_mm >= 0.08) {
                let mins = ((first.ts - now_ts).max(5) / 60).max(5);
                return format!("{kind} starting in about {mins} min");
            }
        }

        // 2. Poor air (AQI >= 100). The index alone does not say whether smoke is the cause.
        if let Some(aqi) = slice[0].aqi_us
            && aqi >= 100
        {
            return format!("Poor air, AQI {aqi} ({})", aqi_category(aqi));
        }

        // 3. Hourly precipitation in next 24h (honoring Freezing / Snow / Rain)
        let now_wet = slice[0].precip_mm >= 0.15;
        if now_wet {
            let kind = slice[0].precip_kind.noun();
            return match slice.iter().skip(1).take(24).find(|h| h.may_be_dry()) {
                Some(h) if h.precip_known => {
                    format!(
                        "{kind} tapering around {}",
                        format_clock(h.ts, self.utc_offset_sec)
                    )
                }
                Some(_) => format!("{kind} now, later hours not reported"),
                None => format!("Steady {} for the next day", kind.to_lowercase()),
            };
        } else if let Some(wet) = slice
            .iter()
            .skip(1)
            .take(24)
            .find(|h| h.precip_mm >= 0.2 || h.precip_p90_mm >= 0.8)
        {
            let kind = wet.precip_kind.noun();
            let time = format_clock(wet.ts, self.utc_offset_sec);
            if wet.precip_mm < 0.15 {
                return format!("Chance of {} around {time}", kind.to_lowercase());
            }
            return format!("{kind} from about {time}");
        }

        // 4. Freezing crossing or next dry stretch
        let freezing_cross = slice
            .windows(2)
            .take(18)
            .find(|w| w[0].temp_c > 0.0 && w[1].temp_c <= 0.0);
        if let Some(w) = freezing_cross {
            return format!(
                "Drops below freezing around {}",
                format_clock(w[1].ts, self.utc_offset_sec)
            );
        }

        // An hour without a report ends the search, since it may not be dry
        if let Some(wet_later) = self
            .slice_for_span(now_ts, Span::Days10)
            .iter()
            .find(|h| h.precip_mm >= 0.3 || !h.precip_known)
            .filter(|h| h.precip_known)
        {
            let days = local_day_index(wet_later.ts, self.utc_offset_sec)
                - local_day_index(now_ts, self.utc_offset_sec);
            if days >= 2 {
                let dt = crate::time::to_local(wet_later.ts, self.utc_offset_sec);
                return format!("Dry until {}", weekday_short(dt.weekday));
            }
        }

        if slice.iter().take(24).any(|h| !h.precip_known) {
            return "Precipitation not reported".into();
        }
        let hi = slice
            .iter()
            .take(24)
            .map(|h| h.temp_c)
            .fold(f64::NEG_INFINITY, f64::max);
        let lo = slice
            .iter()
            .take(24)
            .map(|h| h.temp_c)
            .fold(f64::INFINITY, f64::min);
        format!(
            "Dry next 24 h, {:.0}° to {:.0}{}",
            units.temp(lo),
            units.temp(hi),
            units.temp_unit()
        )
    }
}

fn dominant_kind(kinds: impl Iterator<Item = PrecipKind>) -> PrecipKind {
    let mut best = PrecipKind::Rain;
    for k in kinds {
        match k {
            PrecipKind::Freezing => return PrecipKind::Freezing,
            PrecipKind::Mixed => best = PrecipKind::Mixed,
            PrecipKind::Snow if best != PrecipKind::Mixed => best = PrecipKind::Snow,
            _ => {}
        }
    }
    best
}

pub fn format_honest_temp(mid_c: f64, lo_c: f64, hi_c: f64, units: Units, force_range: bool) -> String {
    let spread = units.temp_spread((hi_c - lo_c).abs());
    let threshold = if units.metric { 2.2 } else { 4.0 };
    if force_range || spread >= threshold {
        let lo = units.temp(lo_c).round() as i32;
        let hi = units.temp(hi_c).round() as i32;
        if lo == hi {
            format!("{lo}°")
        } else {
            format!("{lo}–{hi}°")
        }
    } else {
        format!("{}°", units.temp(mid_c).round() as i32)
    }
}

pub fn deg_to_cardinal(deg: u16) -> &'static str {
    const DIRS: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    let idx = (((deg % 360) as f64 + 22.5) / 45.0) as usize % 8;
    DIRS[idx]
}

pub fn aqi_category(aqi: u16) -> &'static str {
    match aqi {
        0..=50 => "Good",
        51..=100 => "Moderate",
        101..=150 => "Sensitive",
        151..=200 => "Unhealthy",
        201..=300 => "Very unhealthy",
        _ => "Hazardous",
    }
}

pub fn classify_precip_kind(
    code: u8,
    temp_c: f64,
    snow_cm: f64,
    precip_mm: f64,
    precip_p90_mm: f64,
) -> PrecipKind {
    // Explicit freezing rain / drizzle hazard ALWAYS wins
    if matches!(code, 56 | 57 | 66 | 67) {
        return PrecipKind::Freezing;
    }
    let has_any = precip_mm >= 0.05 || precip_p90_mm >= 0.1 || snow_cm > 0.005 || code >= 51;
    if !has_any {
        return PrecipKind::None;
    }
    if snow_cm > 0.01 || matches!(code, 71 | 73 | 75 | 77 | 85 | 86) {
        // Open-Meteo counts 0.7 cm of snow per mm of water. What snow does not account for fell as rain.
        let rain_mm = precip_mm - snow_cm / 0.7;
        return if temp_c > 0.5 && rain_mm > 0.3 * precip_mm {
            PrecipKind::Mixed
        } else {
            PrecipKind::Snow
        };
    }
    if temp_c <= 0.5 {
        PrecipKind::Snow
    } else if temp_c <= 1.8 && snow_cm > 0.002 {
        PrecipKind::Mixed
    } else {
        PrecipKind::Rain
    }
}

pub fn wmo_word(code: u8, kind: PrecipKind) -> &'static str {
    match code {
        0 => "Clear",
        1 => "Fair",
        2 => "Partly",
        3 => "Overcast",
        45 | 48 => "Fog",
        51 | 53 | 55 => "Drizzle",
        56 | 57 => "Freezing",
        61 => "Light rain",
        63 => "Rain",
        65 => "Heavy rain",
        66 | 67 => "Freezing",
        71 => "Light snow",
        73 => "Snow",
        75 => "Heavy snow",
        77 => "Snow grains",
        80..=82 => match kind {
            PrecipKind::Snow => "Snow shwr",
            PrecipKind::Freezing => "Freezing",
            _ => "Showers",
        },
        85 | 86 => "Snow shwr",
        95 => "Storm",
        96 | 99 => "Severe",
        _ => match kind {
            PrecipKind::Freezing => "Freezing",
            PrecipKind::Snow => "Snow",
            PrecipKind::Mixed => "Mix",
            PrecipKind::Rain => "Rain",
            PrecipKind::None => "Cloudy",
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honest_temp_switches_to_range_on_wide_spread() {
        let us = Units { metric: false };
        assert_eq!(format_honest_temp(0.0, -0.5, 0.5, us, false), "32°");
        assert_eq!(format_honest_temp(0.0, -3.0, 2.0, us, false), "27–36°");
    }

    #[test]
    fn gps_fixes_in_different_towns_have_different_keys() {
        let here = Place {
            id: "gps-current".into(),
            is_gps: true,
            ..Place::spokane()
        };
        let seattle = Place {
            lat: 47.61,
            lon: -122.33,
            ..here.clone()
        };
        assert_ne!(here.cache_key(), seattle.cache_key());
        assert!((350.0..380.0).contains(&here.distance_km(&seattle)));
    }

    #[test]
    fn current_hour_lasts_the_whole_hour() {
        let b = crate::sample::spokane_snow();
        let h0 = b.hours[0].ts;
        let first = |now| b.slice_for_span(now, Span::Hours12)[0].ts;
        assert_eq!(first(h0 + 31 * 60), h0);
        assert_eq!(first(h0 + 3599), h0);
        assert_eq!(first(h0 + 3600), b.hours[1].ts);
        // Temperature still moves within the hour
        let (t, lo, hi) = b.temp_at(h0 + 1800, BandWidth::Wide80).unwrap();
        assert!((t - (b.hours[0].temp_c + b.hours[1].temp_c) / 2.0).abs() < 1e-9 && lo <= t && t <= hi);
    }

    #[test]
    fn an_alert_marks_every_hour_it_touches() {
        let mut b = crate::sample::spokane_snow();
        let h0 = b.hours[0].ts;
        b.alerts.truncate(1);
        b.alerts[0].onset = h0 + 1200;
        b.alerts[0].ends = Some(h0 + 4000);
        let on = |ts| !b.active_alerts_at(ts, h0 + 1300).is_empty();
        assert!(!on(h0 - 3600) && on(h0) && on(h0 + 3600) && !on(h0 + 7200));
    }

    #[test]
    fn wet_snow_with_rain_is_mixed() {
        // 0.7 cm of snow is 1 mm of water
        assert_eq!(classify_precip_kind(61, 1.5, 0.7, 3.0, 3.0), PrecipKind::Mixed);
        assert_eq!(classify_precip_kind(73, 1.0, 1.4, 2.0, 2.0), PrecipKind::Snow);
    }

    #[test]
    fn freezing_rain_is_never_snow_and_cold_hollow_is_snow() {
        assert_eq!(
            classify_precip_kind(66, -1.0, 0.0, 1.2, 2.0),
            PrecipKind::Freezing
        );
        assert_eq!(classify_precip_kind(3, -8.0, 0.0, 0.0, 0.9), PrecipKind::Snow);
        assert_eq!(classify_precip_kind(61, 6.0, 0.0, 1.0, 1.5), PrecipKind::Rain);
    }

    #[test]
    fn us_bounds_include_spokane_and_guam_exclude_toronto_and_cancun() {
        assert!(Place::spokane().is_us());
        let guam = Place {
            id: "g".into(),
            name: "Guam".into(),
            region: "GU".into(),
            lat: 13.44,
            lon: 144.79,
            elevation_ft: None,
            is_gps: false,
            country: None,
        };
        let cancun = Place {
            id: "c".into(),
            name: "Cancun".into(),
            region: "MX".into(),
            lat: 21.16,
            lon: -86.85,
            elevation_ft: None,
            is_gps: false,
            country: None,
        };
        assert!(guam.is_us());
        assert!(!cancun.is_us());

        // Inside the rough bounds, so only the country tells it apart
        let toronto = |region: &str, country: Option<&str>| Place {
            name: "Toronto".into(),
            region: region.into(),
            lat: 43.65,
            lon: -79.38,
            country: country.map(Into::into),
            ..guam.clone()
        };
        assert!(!toronto("Ontario, CA", Some("CA")).is_us());
        assert!(!toronto("Ontario, CA", None).is_us(), "saved by an old version");
        assert!(toronto("CA", None).is_us(), "a US state, not a country");
        let pago = Place {
            lat: -14.28,
            lon: -170.70,
            ..guam.clone()
        };
        assert!(pago.is_us());
        let gps = Place {
            region: "47.66°, -117.43°".into(),
            lat: 47.66,
            lon: -117.43,
            is_gps: true,
            ..guam
        };
        assert!(gps.is_us());
    }

    #[test]
    fn an_unreported_hour_is_not_dry() {
        let mut b = crate::sample::spokane_snow();
        b.minutely_15.clear();
        let now = b.hours[0].ts;
        for h in &mut b.hours {
            (h.precip_mm, h.precip_known) = (1.0, true);
        }
        let says = |b: &WeatherBundle| b.next_change_summary(now, Units::default());
        assert!(says(&b).starts_with("Steady"), "{}", says(&b));
        (b.hours[3].precip_mm, b.hours[3].precip_known) = (0.0, false);
        assert!(says(&b).ends_with("later hours not reported"), "{}", says(&b));
        b.hours[3].precip_known = true;
        assert!(says(&b).contains("tapering"), "{}", says(&b));
    }

    #[test]
    fn cardinal_directions() {
        assert_eq!(deg_to_cardinal(0), "N");
        assert_eq!(deg_to_cardinal(225), "SW");
        assert_eq!(deg_to_cardinal(350), "N");
    }
}
