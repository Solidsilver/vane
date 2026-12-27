//! Vector map overlays: NWS hazard areas and NOAA smoke plumes.
use crate::cache::Cache;
use crate::imagery::{fetch_cached, http_get};
use crate::map::{Bounds, Shape, parse_geometry};
use crate::model::{Alert, AlertSeverity};
use crate::nws::parse_alert_feature;
use crate::time::{days_from_civil, now_unix, parse_iso8601, to_local};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

// ---- NWS hazards ----

/// A hazard and where it applies. `detailed` is false until the full text has been fetched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapAlert {
    pub alert: Alert,
    pub shapes: Vec<Shape>,
    pub detailed: bool,
}

impl MapAlert {
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        self.shapes.iter().any(|s| s.contains(lat, lon))
    }

    pub fn kind(&self) -> AlertKind {
        let e = &self.alert.event;
        if e.ends_with("Warning") {
            AlertKind::Warning
        } else if e.ends_with("Watch") {
            AlertKind::Watch
        } else {
            AlertKind::Advisory
        }
    }
}

/// Decides the outline: warnings heavy, watches dashed, everything else thin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AlertKind {
    Advisory,
    Watch,
    Warning,
}

/// Hazards for `bounds`. `error` names what is missing when the picture is partial or old.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MapAlerts {
    pub bounds: Bounds,
    pub fetched_at: i64,
    pub alerts: Vec<MapAlert>,
    pub error: Option<String>,
}

impl MapAlerts {
    /// When the first alert still in force at `now` stops being so.
    pub fn next_expiry(&self, now: i64) -> Option<i64> {
        self.alerts
            .iter()
            .map(|a| a.alert.last_valid())
            .filter(|t| *t >= now)
            .min()
    }

    /// Every unexpired hazard at a point, most serious first.
    pub fn at(&self, lat: f64, lon: f64, now: i64) -> Vec<&MapAlert> {
        let mut hits: Vec<&MapAlert> = self
            .alerts
            .iter()
            .filter(|a| !a.alert.is_expired(now) && a.contains(lat, lon))
            .collect();
        hits.sort_by_key(|a| std::cmp::Reverse((a.kind(), a.alert.severity)));
        hits
    }
}

/// States and territories as (code, west, south, east, north).
const STATES: [(&str, f64, f64, f64, f64); 53] = [
    ("AL", -88.5, 30.1, -84.9, 35.1),
    ("AK", -180.0, 51.0, -129.9, 71.5),
    ("AZ", -114.9, 31.3, -109.0, 37.1),
    ("AR", -94.7, 33.0, -89.6, 36.6),
    ("CA", -124.5, 32.5, -114.1, 42.1),
    ("CO", -109.1, 36.9, -102.0, 41.1),
    ("CT", -73.8, 40.9, -71.7, 42.1),
    ("DE", -75.8, 38.4, -75.0, 39.9),
    ("DC", -77.2, 38.7, -76.9, 39.0),
    ("FL", -87.7, 24.4, -79.9, 31.1),
    ("GA", -85.7, 30.3, -80.8, 35.1),
    ("HI", -160.6, 18.8, -154.7, 22.4),
    ("ID", -117.3, 41.9, -111.0, 49.1),
    ("IL", -91.6, 36.9, -87.0, 42.6),
    ("IN", -88.1, 37.7, -84.7, 41.8),
    ("IA", -96.7, 40.3, -90.1, 43.6),
    ("KS", -102.1, 36.9, -94.5, 40.1),
    ("KY", -89.6, 36.4, -81.9, 39.2),
    ("LA", -94.1, 28.9, -88.7, 33.1),
    ("ME", -71.1, 42.9, -66.9, 47.5),
    ("MD", -79.5, 37.8, -75.0, 39.8),
    ("MA", -73.6, 41.2, -69.9, 42.9),
    ("MI", -90.5, 41.6, -82.1, 48.4),
    ("MN", -97.3, 43.4, -89.4, 49.4),
    ("MS", -91.7, 30.1, -88.0, 35.1),
    ("MO", -95.8, 35.9, -89.0, 40.7),
    ("MT", -116.1, 44.3, -104.0, 49.1),
    ("NE", -104.1, 39.9, -95.3, 43.1),
    ("NV", -120.1, 35.0, -114.0, 42.1),
    ("NH", -72.6, 42.6, -70.6, 45.4),
    ("NJ", -75.6, 38.9, -73.8, 41.4),
    ("NM", -109.1, 31.3, -103.0, 37.1),
    ("NY", -79.8, 40.4, -71.8, 45.1),
    ("NC", -84.4, 33.8, -75.4, 36.6),
    ("ND", -104.1, 45.9, -96.5, 49.1),
    ("OH", -84.9, 38.4, -80.5, 42.4),
    ("OK", -103.1, 33.6, -94.4, 37.1),
    ("OR", -124.7, 41.9, -116.4, 46.3),
    ("PA", -80.6, 39.7, -74.6, 42.6),
    ("PR", -67.4, 17.8, -65.2, 18.6),
    ("RI", -71.9, 41.1, -71.1, 42.1),
    ("SC", -83.4, 32.0, -78.5, 35.3),
    ("SD", -104.1, 42.4, -96.4, 46.0),
    ("TN", -90.4, 34.9, -81.6, 36.7),
    ("TX", -106.7, 25.8, -93.5, 36.6),
    ("UT", -114.1, 36.9, -109.0, 42.1),
    ("VT", -73.5, 42.7, -71.4, 45.1),
    ("VA", -83.7, 36.5, -75.2, 39.5),
    ("WA", -124.8, 45.5, -116.9, 49.1),
    ("WV", -82.7, 37.1, -77.7, 40.7),
    ("WI", -92.9, 42.4, -86.2, 47.4),
    ("WY", -111.1, 40.9, -104.0, 45.1),
    ("GU", 144.6, 13.2, 145.0, 13.7),
];

pub fn states_in(bounds: &Bounds) -> Vec<&'static str> {
    STATES
        .iter()
        .filter(|&&(_, w, s, e, n)| bounds.intersects(&Bounds { w, s, e, n }))
        .map(|s| s.0)
        .collect()
}

/// Hazards touching `bounds`.
///
/// `api.weather.gov` has the full text but no shape for most alerts (winter, wind, and flood products
/// are issued by zone). NOAA's hazard map service has the shapes under the same alert ids. Both are
/// fetched and joined, so a winter storm warning is drawn as well as a tornado warning.
pub fn fetch_alerts(cache: Option<&Cache>, bounds: Bounds, zoom: f64) -> Result<MapAlerts, String> {
    let b = bounds;
    let key = format!("hazards:{},{},{},{}:{:.0}", b.w, b.s, b.e, b.n, zoom);
    let old: Option<MapAlerts> = cache
        .and_then(|c| c.get_blob(&key))
        .and_then(|(bytes, _)| serde_json::from_slice(&bytes).ok());
    if let Some(o) = &old
        && now_unix() - o.fetched_at < 110
    {
        return Ok(o.clone());
    }

    let states = states_in(&b);
    let api_url = match states.len() {
        // A nationwide view needs no filter
        n if n > 20 => "https://api.weather.gov/alerts/active".to_string(),
        _ => format!("https://api.weather.gov/alerts/active?area={}", states.join(",")),
    };
    // About one pixel of simplification
    let tolerance = 360.0 / (256.0 * zoom.exp2());
    let shapes_url = format!(
        "https://mapservices.weather.noaa.gov/eventdriven/rest/services/WWA/watch_warn_adv/MapServer/1/query\
         ?where=1%3D1&geometry={},{},{},{}&geometryType=esriGeometryEnvelope&inSR=4326&outSR=4326\
         &spatialRel=esriSpatialRelIntersects&outFields=cap_id,prod_type,phenom,sig,onset,ends,expiration\
         &maxAllowableOffset={tolerance:.4}&geometryPrecision=3&f=geojson",
        b.w, b.s, b.e, b.n
    );
    let features = |url: &str| -> Result<Value, String> {
        let v: Value = serde_json::from_slice(&http_get(url)?)
            .map_err(|_| "Unexpected reply from server".to_string())?;
        if v["features"].is_array() {
            Ok(v)
        } else {
            Err("Unexpected reply from server".into())
        }
    };
    let (api, shapes) = std::thread::scope(|s| {
        let api = s.spawn(|| {
            if states.is_empty() {
                Ok(Value::Null)
            } else {
                features(&api_url)
            }
        });
        let shapes = features(&shapes_url);
        (
            api.join().unwrap_or_else(|_| Err("Alerts request failed".into())),
            shapes,
        )
    });

    let now = now_unix();
    let error = match (&api, &shapes) {
        (Err(e), Err(_)) => {
            // Older hazards that have not expired are better than an empty map, if labelled
            return match old {
                Some(mut o) => {
                    o.error = Some(e.clone());
                    Ok(o)
                }
                None => Err(e.clone()),
            };
        }
        (Err(_), _) => Some("Alert text unavailable".to_string()),
        (_, Err(_)) => Some("Some alert areas unavailable".to_string()),
        _ => None,
    };
    let out = MapAlerts {
        bounds: b,
        fetched_at: now,
        alerts: join_alerts(api.as_ref().ok(), shapes.as_ref().ok(), now),
        error,
    };
    if out.error.is_none()
        && let (Some(c), Ok(json)) = (cache, serde_json::to_vec(&out))
    {
        c.put_blob(&key, &json);
    }
    Ok(out)
}

/// Marine products have no state, so the state query never lists them.
const MARINE: [&str; 11] = ["SC", "GL", "SR", "HF", "SE", "UP", "BW", "RB", "SI", "MA", "MF"];

/// Joins full alerts from the NWS API with shapes from the hazard map service by CAP id.
pub fn join_alerts(api: Option<&Value>, shapes: Option<&Value>, now: i64) -> Vec<MapAlert> {
    let list = |v: Option<&Value>| -> Vec<Value> {
        v.and_then(|v| v["features"].as_array())
            .cloned()
            .unwrap_or_default()
    };
    let mut by_id: HashMap<String, MapAlert> = HashMap::new();
    let mut order = Vec::new();
    for f in list(api) {
        let Some(alert) = parse_alert_feature(&f, now).filter(|a| a.event != "Test Message") else {
            continue;
        };
        order.push(alert.id.clone());
        by_id.insert(
            alert.id.clone(),
            MapAlert {
                shapes: parse_geometry(&f["geometry"]),
                alert,
                detailed: true,
            },
        );
    }
    let exact: Vec<String> = by_id
        .iter()
        .filter(|(_, a)| !a.shapes.is_empty())
        .map(|(id, _)| id.clone())
        .collect();
    for f in list(shapes) {
        let p = &f["properties"];
        let text = |k: &str| p[k].as_str().unwrap_or("");
        let id = text("cap_id").to_string();
        // The API's own polygon is the forecaster's drawing; keep it
        if id.is_empty() || exact.contains(&id) {
            continue;
        }
        if let Some(a) = by_id.get_mut(&id) {
            a.shapes.extend(parse_geometry(&f["geometry"]));
            continue;
        }
        // The API answered and does not list it, so it was cancelled or replaced
        if api.is_some_and(|v| !v.is_null()) && !MARINE.contains(&text("phenom")) {
            continue;
        }
        let expires = parse_iso8601(text("expiration"), 0).unwrap_or(now + 3600);
        let alert = Alert {
            id: id.clone(),
            event: text("prod_type").to_string(),
            headline: text("prod_type").to_string(),
            description: String::new(),
            instruction: None,
            severity: match text("sig") {
                "W" => AlertSeverity::Severe,
                "A" => AlertSeverity::Moderate,
                _ => AlertSeverity::Minor,
            },
            onset: parse_iso8601(text("onset"), 0).unwrap_or(now),
            ends: parse_iso8601(text("ends"), 0),
            message_expires: expires,
            area: String::new(),
            references: Vec::new(),
        };
        if alert.is_expired(now) {
            continue;
        }
        order.push(id.clone());
        by_id.insert(
            id,
            MapAlert {
                alert,
                shapes: parse_geometry(&f["geometry"]),
                detailed: false,
            },
        );
    }
    let mut out: Vec<MapAlert> = order
        .iter()
        .filter_map(|id| by_id.remove(id))
        .filter(|a| !a.shapes.is_empty())
        .collect();
    // Drawn in this order, so warnings end up on top
    out.sort_by_key(|a| (a.kind(), a.alert.severity));
    out
}

/// Full text for an alert known only by its shape.
pub fn fetch_alert(id: &str) -> Result<Alert, String> {
    if !crate::nws::is_plain_id(id) {
        return Err("Unexpected reply from server".into());
    }
    let bytes = http_get(&format!("https://api.weather.gov/alerts/{id}"))?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| "Unexpected reply from server".to_string())?;
    parse_alert_feature(&v, now_unix()).ok_or_else(|| "This alert has ended".into())
}

// ---- NOAA HMS smoke ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum SmokeDensity {
    Light,
    Medium,
    Heavy,
}

impl SmokeDensity {
    pub const ALL: [Self; 3] = [Self::Light, Self::Medium, Self::Heavy];

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Medium => "Medium",
            Self::Heavy => "Heavy",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SmokePlume {
    pub density: SmokeDensity,
    pub start: i64,
    pub end: i64,
    pub shape: Shape,
}

/// One day of analyst-drawn plumes over North America. Drawn from daylight satellite passes.
#[derive(Debug, Clone)]
pub struct Smoke {
    /// Midnight UTC of the analysis day.
    pub day: i64,
    pub plumes: Vec<SmokePlume>,
    pub error: Option<String>,
}

impl Smoke {
    pub fn densest_at(&self, lat: f64, lon: f64) -> Option<SmokeDensity> {
        self.plumes
            .iter()
            .filter(|p| p.shape.contains(lat, lon))
            .map(|p| p.density)
            .max()
    }

    /// First and last satellite time used, if there are plumes.
    pub fn window(&self) -> Option<(i64, i64)> {
        Some((
            self.plumes.iter().map(|p| p.start).min()?,
            self.plumes.iter().map(|p| p.end).max()?,
        ))
    }
}

/// Today's analysis (UTC), or yesterday's until today's is first published.
pub fn fetch_smoke(cache: Option<&Cache>) -> Result<Smoke, String> {
    let today = now_unix().div_euclid(86_400) * 86_400;
    let mut last = String::new();
    for day in [today, today - 86_400] {
        let c = to_local(day, 0);
        let url = format!(
            "https://satepsanone.nesdis.noaa.gov/pub/FIRE/web/HMS/Smoke_Polygons/KML/{:04}/{:02}/hms_smoke{:04}{:02}{:02}.kml",
            c.year, c.month, c.year, c.month, c.day
        );
        match fetch_cached(cache, &format!("smoke:{day}"), &url, 1800, |b| {
            b.windows(6).any(|w| w == b"</kml>")
        }) {
            Ok(got) => {
                return Ok(Smoke {
                    day,
                    plumes: parse_smoke_kml(&String::from_utf8_lossy(&got.bytes)),
                    error: got.error,
                });
            }
            Err(e) => {
                // Only "not published yet" falls through to yesterday, but offline a cached copy will do
                last = e.message;
            }
        }
    }
    Err(last)
}

/// The text between `open` and `close`, and what follows.
fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
    let from = s.find(open)? + open.len();
    let len = s[from..].find(close)?;
    Some((&s[from..from + len], &s[from + len + close.len()..]))
}

/// HMS smoke KML: one placemark per plume, with density and times in its description.
pub fn parse_smoke_kml(kml: &str) -> Vec<SmokePlume> {
    let mut out = Vec::new();
    let mut rest = kml;
    while let Some((mark, next)) = between(rest, "<Placemark", "</Placemark>") {
        rest = next;
        let field = |name: &str| {
            let from = mark.find(name)? + name.len();
            let v = &mark[from..];
            Some(v[..v.find('<').unwrap_or(v.len())].trim())
        };
        let density = match field("Density:") {
            Some("Light") => SmokeDensity::Light,
            Some("Medium") => SmokeDensity::Medium,
            Some("Heavy") => SmokeDensity::Heavy,
            _ => continue,
        };
        let (Some(start), Some(end)) = (
            field("Start Time:").and_then(parse_hms_time),
            field("End Time:").and_then(parse_hms_time),
        ) else {
            continue;
        };
        let mut polys = mark;
        while let Some((poly, next)) = between(polys, "<Polygon", "</Polygon>") {
            polys = next;
            let mut rings = Vec::new();
            let mut r = poly;
            while let Some((coords, next)) = between(r, "<coordinates>", "</coordinates>") {
                r = next;
                rings.push(
                    coords
                        .split_whitespace()
                        .filter_map(|p| {
                            let mut n = p.split(',').map(str::parse::<f64>);
                            Some((n.next()?.ok()?, n.next()?.ok()?))
                        })
                        .filter(|(x, y)| x.is_finite() && y.is_finite())
                        .collect(),
                );
            }
            if let Some(shape) = Shape::new(rings) {
                out.push(SmokePlume {
                    density,
                    start,
                    end,
                    shape,
                });
            }
        }
    }
    out
}

/// `2026227 1200UTC`: year, day of year, and UTC time.
fn parse_hms_time(s: &str) -> Option<i64> {
    let (date, time) = s.trim_end_matches("UTC").trim().split_once(' ')?;
    let time: i64 = time.trim().parse().ok()?;
    let year: i32 = date.get(..4)?.parse().ok()?;
    let day: i64 = date.get(4..)?.parse().ok()?;
    let days = days_from_civil(year, 1, 1) + day - 1;
    Some(days * 86_400 + time / 100 * 3600 + time % 100 * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::map::Viewport;
    use serde_json::json;

    fn square(w: f64, s: f64, e: f64, n: f64) -> Value {
        json!({"type": "Polygon", "coordinates": [[[w, s], [e, s], [e, n], [w, n], [w, s]]]})
    }

    #[test]
    fn zone_alerts_get_their_shapes_from_the_hazard_service() {
        let now = parse_iso8601("2026-12-26T14:00:00Z", 0).unwrap();
        let props = |id: &str, event: &str| {
            json!({"id": id, "status": "Actual", "event": event, "severity": "Severe", "description": "Text.",
                   "onset": "2026-12-26T12:00:00Z", "ends": "2026-12-27T12:00:00Z", "expires": "2026-12-27T00:00:00Z"})
        };
        let api = json!({"features": [
            {"geometry": null, "properties": props("winter", "Winter Storm Warning")},
            {"geometry": square(-118.0, 47.0, -117.0, 48.0), "properties": props("flood", "Flood Advisory")},
            {"geometry": null, "properties": props("nowhere", "Wind Advisory")}
        ]});
        let wwa = |id: &str, phenom: &str, sig: &str| {
            json!({"geometry": square(-119.0, 46.0, -116.0, 49.0),
                   "properties": {"cap_id": id, "prod_type": "Some Product", "phenom": phenom, "sig": sig,
                                  "onset": "2026-12-26T06:00:00-08:00", "ends": "2026-12-27T04:00:00-08:00",
                                  "expiration": "2026-12-26T18:45:00-08:00"}})
        };
        let shapes = json!({"features": [wwa("winter", "WS", "W"), wwa("flood", "FA", "Y"), wwa("gone", "WI", "Y"), wwa("sea", "SC", "Y")]});

        let got = join_alerts(Some(&api), Some(&shapes), now);
        let ids: Vec<&str> = got.iter().map(|a| a.alert.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert_eq!(ids[2], "winter", "warnings draw last, on top");
        assert!(!ids.contains(&"gone") && !ids.contains(&"nowhere"));
        let flood = got.iter().find(|a| a.alert.id == "flood").unwrap();
        assert_eq!(flood.shapes.len(), 1, "the API's own polygon wins");
        assert!(!got.iter().find(|a| a.alert.id == "sea").unwrap().detailed);

        let all = MapAlerts {
            bounds: Viewport::new(47.6, -117.4, 7.0, 360.0, 480.0).bounds(),
            fetched_at: now,
            alerts: got,
            error: None,
        };
        let hits = all.at(47.5, -117.5, now);
        assert_eq!((hits.len(), hits[0].alert.id.as_str()), (3, "winter"));
        assert_eq!(all.at(46.5, -116.5, now).len(), 2);
        assert!(all.at(47.5, -117.5, now + 2 * 86_400).is_empty(), "expired");

        // Without the API the shapes still show
        assert_eq!(join_alerts(None, Some(&shapes), now).len(), 4);
    }

    #[test]
    fn states_for_the_spokane_view() {
        let b = Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0).bounds();
        assert_eq!(states_in(&b.padded()), ["ID", "MT", "OR", "WA"]);
        assert!(b.padded().contains_bounds(&b));
    }

    #[test]
    fn smoke_kml_reads_density_times_and_rings() {
        let kml = r#"<kml><Placemark><description><![CDATA[<div>Start Time: 2026227 1200UTC<br>End Time: 2026227 1530UTC<br>Density: Heavy<br>Satellite: GOES-WEST</div>]]></description>
            <Polygon><outerBoundaryIs><LinearRing><coordinates>
              -119.0,47.0,0 -117.0,47.0,0 -117.0,49.0,0 -119.0,49.0,0 -119.0,47.0,0
            </coordinates></LinearRing></outerBoundaryIs></Polygon></Placemark>
            <Placemark><description>Start Time: 2026227 1200UTC<br>End Time: 2026227 2000UTC<br>Density: Light<br></description>
            <Polygon><coordinates>-125,40,0 -110,40,0 -110,50,0 -125,50,0</coordinates></Polygon></Placemark>
            <Placemark><description>Density: Unknown<br></description></Placemark></kml>"#;
        let plumes = parse_smoke_kml(kml);
        assert_eq!(plumes.len(), 2);
        assert_eq!(plumes[0].start, parse_iso8601("2026-08-15T12:00:00Z", 0).unwrap());
        assert_eq!(plumes[0].end - plumes[0].start, 12_600);
        let smoke = Smoke {
            day: 0,
            plumes,
            error: None,
        };
        assert_eq!(smoke.densest_at(47.66, -117.43), Some(SmokeDensity::Heavy));
        assert_eq!(smoke.densest_at(42.0, -120.0), Some(SmokeDensity::Light));
        assert_eq!(smoke.densest_at(30.0, -90.0), None);
        assert!(parse_smoke_kml("<kml><Document/></kml>").is_empty());
    }

    /// Every map endpoint, through the same code the app runs: `sh cargo.sh test -- --ignored --nocapture live`
    #[test]
    #[ignore = "needs the network"]
    fn live_endpoints_answer() {
        use crate::grid::*;
        use crate::imagery::*;
        let cache = Cache::open(std::path::Path::new(":memory:")).unwrap();
        let c = Some(&cache);
        let v = Viewport::new(47.6588, -117.4260, 7.0, 360.0, 480.0);

        let radar = fetch_radar_latest(c, RadarSector::Conus).unwrap();
        assert!(
            now_unix() - radar.ts < 1800,
            "radar is {} s old",
            now_unix() - radar.ts
        );
        for ts in radar_frames(radar.ts) {
            let png = fetch_tile(
                c,
                &format!("r{ts}"),
                &radar_url(RadarSector::Conus, ts, 7, 22, 44),
            )
            .unwrap();
            println!("radar {ts}: {} B", png.len());
        }
        for (goes, x) in [(Goes::West, 5), (Goes::East, 8)] {
            let sat = fetch_satellite_latest(c, goes).unwrap();
            assert!(now_unix() - sat.ts < 3600);
            let png = fetch_tile(c, goes.name(), &satellite_url(goes, 5, x, 11)).unwrap();
            println!("{} {}: {} B", goes.name(), sat.ts, png.len());
        }
        let smoke = fetch_smoke(c).unwrap();
        println!("smoke day {}: {} plumes", smoke.day, smoke.plumes.len());
        let points = grid_points(&v);
        let (model, dust) = (
            fetch_model(c, &points).unwrap(),
            fetch_particles(c, &points).unwrap(),
        );
        for ahead in [-2 * 3600, 0, 24 * 3600] {
            let ts = now_unix() + ahead;
            println!(
                "model at {ahead:+} s: {:?}, {:.1} µg/m³",
                model.at_time(ts).unwrap().at(47.6588, -117.4260).unwrap(),
                dust.at_time(ts).unwrap().at(47.6588, -117.4260).unwrap()
            );
        }
        let alerts = fetch_alerts(c, v.bounds().padded(), 7.0).unwrap();
        assert_eq!(alerts.error, None);
        println!(
            "{} hazards with shapes, {} bytes cached",
            alerts.alerts.len(),
            serde_json::to_vec(&alerts).unwrap().len()
        );
        for a in alerts.at(47.6588, -117.4260, now_unix()) {
            println!(
                "over Spokane: {} ({} points)",
                a.alert.event,
                a.shapes.iter().map(|s| s.rings[0].len()).sum::<usize>()
            );
        }
    }
}
