//! US National Weather Service (api.weather.gov) METAR observations and active CAP alerts.
use crate::cache::Cache;
use crate::model::{Alert, AlertSeverity, Observation, Place};
use crate::open_meteo::friendly_http_error;
use crate::time::{now_unix, parse_iso8601};
use serde_json::Value;
use std::time::Duration;

const USER_AGENT: &str = "(Vane/0.1, https://github.com/solidsilver/vane)";

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .https_only(true)
        .user_agent(USER_AGENT)
        .build()
        .into()
}

const API: &str = "https://api.weather.gov/";
/// NWS answered that a place is outside the area it covers.
pub const NOT_COVERED: &str = "Outside the area NWS covers";

/// Safe to put in an address: station and alert ids come from replies.
pub(crate) fn is_plain_id(id: &str) -> bool {
    (1..=200).contains(&id.len())
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
}

/// Freshest measurement (<90 min) from the nearest 3 NWS stations. `Ok(None)` means the stations
/// answered but have nothing recent; `Err` means none could be reached.
pub fn fetch_observation(place: &Place, cache: Option<&Cache>) -> Result<Option<Observation>, String> {
    if !place.is_us() {
        return Ok(None);
    }
    let agent = http_agent();
    let stations = resolve_stations(&agent, place, cache)?;
    let now = now_unix();
    let mut answered = false;
    let mut error = None;

    for (station_id, station_name) in stations.into_iter().filter(|(id, _)| is_plain_id(id)).take(3) {
        let obs_url = format!("https://api.weather.gov/stations/{station_id}/observations/latest");
        let mut resp = match agent
            .get(&obs_url)
            .header("Accept", "application/geo+json")
            .call()
        {
            Ok(r) => r,
            Err(e) => {
                error = Some(friendly_http_error(&e));
                continue;
            }
        };
        let Ok(body) = resp.body_mut().read_to_string() else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(&body) else {
            continue;
        };
        answered = true;
        if let Some(obs) = parse_observation(&val, &station_id, &station_name, now) {
            return Ok(Some(obs));
        }
    }
    match error {
        Some(e) if !answered => Err(e),
        _ => Ok(None),
    }
}

fn parse_observation(val: &Value, station_id: &str, station_name: &str, now: i64) -> Option<Observation> {
    let props = val.get("properties")?;
    let temp_c = props.get("temperature")?.get("value")?.as_f64()?;
    // Require a valid timestamp and reject observations older than 90 minutes (#5)
    let observed_at = props
        .get("timestamp")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_iso8601(s, 0))?;
    let obs = Observation {
        temp_c,
        feels_like_c: props
            .get("windChill")
            .and_then(|v| v.get("value"))
            .and_then(|v| v.as_f64())
            .or_else(|| {
                props
                    .get("heatIndex")
                    .and_then(|v| v.get("value"))
                    .and_then(|v| v.as_f64())
            })
            .or(Some(temp_c)),
        station_id: station_id.to_string(),
        station_name: station_name.to_string(),
        observed_at,
        condition: props
            .get("textDescription")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Observed")
            .to_string(),
    };
    obs.is_fresh(now).then_some(obs)
}

fn resolve_stations(
    agent: &ureq::Agent,
    place: &Place,
    cache: Option<&Cache>,
) -> Result<Vec<(String, String)>, String> {
    if let Some(c) = cache
        && let Some(list) = c.get_nws_stations(place.lat, place.lon)
    {
        return Ok(list);
    }

    let pts_url = format!("https://api.weather.gov/points/{:.2},{:.2}", place.lat, place.lon);
    let pts_str = agent
        .get(&pts_url)
        .header("Accept", "application/geo+json")
        .call()
        .map_err(|e| friendly_http_error(&e))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("nws points read: {e}"))?;
    let pts: Value = serde_json::from_str(&pts_str).map_err(|e| format!("nws points json: {e}"))?;

    let stations_url = pts
        .get("properties")
        .and_then(|p| p.get("observationStations"))
        .and_then(|v| v.as_str())
        .filter(|u| u.starts_with(API))
        .ok_or("nws observationStations missing")?;

    let stations_str = agent
        .get(stations_url)
        .header("Accept", "application/geo+json")
        .call()
        .map_err(|e| friendly_http_error(&e))?
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("nws stations read: {e}"))?;
    let stations: Value =
        serde_json::from_str(&stations_str).map_err(|e| format!("nws stations json: {e}"))?;

    let mut out = Vec::new();
    if let Some(features) = stations.get("features").and_then(|v| v.as_array()) {
        for f in features.iter().take(3) {
            let Some(props) = f.get("properties") else {
                continue;
            };
            let Some(id) = props
                .get("stationIdentifier")
                .and_then(|v| v.as_str())
                .filter(|id| is_plain_id(id))
            else {
                continue;
            };
            let name = props.get("name").and_then(|v| v.as_str()).unwrap_or(id);
            out.push((id.to_string(), name.to_string()));
        }
    }

    if let Some(c) = cache {
        c.put_nws_stations(place.lat, place.lon, &out);
    }
    Ok(out)
}

/// Fetch active NWS CAP alerts for `place`. Returns `Err` on failure so cached alerts are never silently erased (C1).
pub fn fetch_active_alerts(place: &Place) -> Result<Vec<Alert>, String> {
    if !place.is_us() {
        return Ok(Vec::new());
    }
    let agent = http_agent();
    let url = format!(
        "https://api.weather.gov/alerts/active?point={:.2},{:.2}",
        place.lat, place.lon
    );
    let mut resp = agent
        .get(&url)
        .header("Accept", "application/geo+json")
        .call()
        .map_err(|e| match e {
            // The address is always well formed, so this is about the point
            ureq::Error::StatusCode(400) => NOT_COVERED.to_string(),
            e => friendly_http_error(&e),
        })?;
    let body = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("nws alerts read: {e}"))?;
    let val: Value = serde_json::from_str(&body).map_err(|e| format!("nws alerts json: {e}"))?;
    parse_alerts_geojson(&val, now_unix())
}

/// A reply without a feature list is an error, not an all-clear.
pub fn parse_alerts_geojson(val: &Value, now: i64) -> Result<Vec<Alert>, String> {
    let features = val
        .get("features")
        .and_then(|v| v.as_array())
        .ok_or("Unexpected reply from NWS")?;
    Ok(features
        .iter()
        .filter_map(|f| parse_alert_feature(f, now))
        .collect())
}

/// One alert feature, or `None` for tests, drafts, and expired alerts.
pub fn parse_alert_feature(f: &Value, now: i64) -> Option<Alert> {
    let p = f.get("properties")?;
    // Ignore test / draft / exercise messages (#6)
    if let Some(status) = p.get("status").and_then(|v| v.as_str())
        && status != "Actual"
    {
        return None;
    }
    let id = p
        .get("id")
        .and_then(|v| v.as_str())
        .or_else(|| f.get("id").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let event = p
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("Weather Alert")
        .to_string();
    let headline = p
        .get("headline")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&event)
        .to_string();
    let description = reflow_nws_text(p.get("description").and_then(|v| v.as_str()).unwrap_or(""));
    let instruction = p
        .get("instruction")
        .and_then(|v| v.as_str())
        .map(reflow_nws_text)
        .filter(|s| !s.is_empty());
    let severity = match p.get("severity").and_then(|v| v.as_str()).unwrap_or("") {
        "Extreme" => AlertSeverity::Extreme,
        "Severe" => AlertSeverity::Severe,
        "Moderate" => AlertSeverity::Moderate,
        _ => AlertSeverity::Minor,
    };

    // Chain `.and_then(Value::as_str)` so JSON `null` falls through cleanly (C2)
    let onset = p
        .get("onset")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_iso8601(s, 0))
        .or_else(|| {
            p.get("effective")
                .and_then(|v| v.as_str())
                .and_then(|s| parse_iso8601(s, 0))
        })
        .unwrap_or(now);

    // Keep `ends` as Option<i64> ("until further notice" when NWS sends `ends: null`) (C2)
    let ends = p
        .get("ends")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_iso8601(s, 0));

    let message_expires = p
        .get("expires")
        .and_then(|v| v.as_str())
        .and_then(|s| parse_iso8601(s, 0))
        .unwrap_or(onset + 12 * 3600);

    let area = p
        .get("areaDesc")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let references = p
        .get("references")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|r| r.get("identifier").and_then(|v| v.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let alert = Alert {
        id,
        event,
        headline,
        description,
        instruction,
        severity,
        onset,
        ends,
        message_expires,
        area,
        references,
    };
    (!alert.is_expired(now)).then_some(alert)
}

/// Reflow NWS 72-column hard line wraps while preserving paragraph breaks and bullet lines.
pub fn reflow_nws_text(raw: &str) -> String {
    let mut paragraphs = Vec::new();
    let mut cur = String::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            if !cur.is_empty() {
                paragraphs.push(std::mem::take(&mut cur));
            }
        } else if t.starts_with(['*', '-']) || crate::alert_text::is_period(t) {
            if !cur.is_empty() {
                paragraphs.push(std::mem::take(&mut cur));
            }
            cur.push_str(t);
        } else {
            // "low-" at the end of a line goes on as "low-lying"
            let hyphen = cur.ends_with('-') && cur[..cur.len() - 1].ends_with(char::is_alphabetic);
            if !cur.is_empty() && !hyphen {
                cur.push(' ');
            }
            cur.push_str(t);
        }
    }
    if !cur.is_empty() {
        paragraphs.push(cur);
    }
    paragraphs.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_cannot_change_the_address() {
        assert!(is_plain_id("KGEG") && is_plain_id("urn:oid:2.49.0.1.840.0.8e.001.1"));
        for bad in ["", "../points", "a/b", "a?b", "a%2fb", "a b", "a..b"] {
            assert!(!is_plain_id(bad), "{bad}");
        }
    }

    #[test]
    fn handles_null_ends_update_references_and_filters_test_status() {
        let now = parse_iso8601("2026-12-26T14:00:00-08:00", 0).unwrap();
        let json: Value = serde_json::json!({
            "features": [
                {
                    "properties": {
                        "id": "urn:oid:flood-2",
                        "status": "Actual",
                        "event": "Flood Warning",
                        "headline": "Flood Warning issued",
                        "description": "Minor flooding\nis forecast.\n\n* WHERE...Spokane River.",
                        "severity": "Severe",
                        "onset": "2026-12-26T12:00:00-08:00",
                        "ends": null,
                        "expires": "2026-12-27T12:00:00-08:00",
                        "areaDesc": "Spokane County",
                        "references": [{"identifier": "urn:oid:flood-1"}]
                    }
                },
                {
                    "properties": {
                        "id": "urn:oid:test-1",
                        "status": "Test",
                        "event": "Test Warning",
                        "onset": "2026-12-26T12:00:00-08:00",
                        "ends": "2026-12-27T12:00:00-08:00"
                    }
                }
            ]
        });

        assert!(parse_alerts_geojson(&serde_json::json!({"title": "error"}), now).is_err());
        let alerts = parse_alerts_geojson(&json, now).unwrap();
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].ends, None); // C2: null ends preserved as None ("until further notice")
        assert_eq!(alerts[0].references, vec!["urn:oid:flood-1"]);
        assert_eq!(
            alerts[0].description,
            "Minor flooding is forecast.\n\n* WHERE...Spokane River."
        );
    }
}
