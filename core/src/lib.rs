//! Pure-Rust weather engine: NWS observations & alerts, Open-Meteo ensemble & AQI,
//! SQLite WAL cache, and the map's base layer, imagery, and overlays.
pub mod basemap;
pub mod cache;
pub mod imagery;
pub mod map;
pub mod model;
pub mod nws;
pub mod open_meteo;
pub mod overlays;
pub mod sample;
pub mod time;

use cache::Cache;
use model::{Alert, AlertSeverity, Place, WeatherBundle};
use time::now_unix;

/// Fetch fresh weather for `place`, running Open-Meteo and NWS concurrently (#11).
/// On NWS alert/observation failure, carries forward unexpired cached alerts and flags status honestly (C1).
pub fn fetch_weather(place: &Place, cache: Option<&Cache>) -> Result<WeatherBundle, String> {
    let prev = cache.and_then(|c| c.get_bundle(&place.id).ok().flatten());
    let now = now_unix();

    // Run Open-Meteo and NWS alerts concurrently; observation uses cache so fetch right alongside
    let (om_res, alerts_res) = std::thread::scope(|s| {
        let om_h = s.spawn(|| open_meteo::fetch_all(place));
        let al_h = s.spawn(|| nws::fetch_active_alerts(place));
        (
            om_h.join()
                .unwrap_or_else(|_| Err("open-meteo thread failed".into())),
            al_h.join()
                .unwrap_or_else(|_| Err("nws alerts thread failed".into())),
        )
    });

    let om = om_res?;
    let obs_res = nws::fetch_observation(place, cache);

    let (observation, obs_ok) = match obs_res {
        Ok(obs) => (obs, true),
        Err(_) => {
            let carried = prev
                .as_ref()
                .and_then(|b| b.observation.clone())
                .filter(|o| o.is_fresh(now));
            (carried, false)
        }
    };

    let (alerts, alerts_checked_at, alerts_ok) = match alerts_res {
        Ok(list) => (list, Some(now), true),
        Err(_) => {
            let carried: Vec<Alert> = prev
                .as_ref()
                .map(|b| b.alerts.iter().filter(|a| !a.is_expired(now)).cloned().collect())
                .unwrap_or_default();
            let prev_ts = prev.as_ref().and_then(|b| b.alerts_checked_at);
            (carried, prev_ts, false)
        }
    };

    let mut parts = Vec::new();
    if let Some(obs) = &observation {
        parts.push(format!("NWS {}", obs.station_id));
    }
    if om.has_ensemble {
        parts.push(format!(
            "Open-Meteo GFS ({} runs, bias-centred)",
            om.ensemble_members
        ));
    } else {
        parts.push("Open-Meteo (estimated spread)".into());
    }
    if om.has_aqi {
        parts.push("AQI".into());
    }

    let bundle = WeatherBundle {
        place: place.clone(),
        utc_offset_sec: om.utc_offset_sec,
        fetched_at: now,
        model_summary: parts.join(" + "),
        has_ensemble: om.has_ensemble,
        ensemble_members: om.ensemble_members,
        alerts_checked_at,
        alerts_ok,
        obs_ok,
        observation,
        minutely_15: om.minutely_15,
        hours: om.hours,
        sun_events: om.sun_events,
        alerts,
    };

    if let Some(c) = cache {
        let _ = c.put_bundle(&bundle);
    }
    Ok(bundle)
}

/// Returns unseen NWS alerts matching `min_severity` WITHOUT marking them seen (C3).
/// Deduplicates NWS `Update` messages whose referenced predecessor was already delivered (#6).
/// Caller MUST call `cache.mark_alert_seen(&alert.id)` only after delivery succeeds.
pub fn unseen_alerts(places: &[Place], cache: &Cache, min_severity: AlertSeverity) -> Vec<(Place, Alert)> {
    let mut newly = Vec::new();
    let mut seen_this_pass = std::collections::HashSet::new();
    for place in places {
        if !place.is_us() {
            continue;
        }
        let Ok(alerts) = nws::fetch_active_alerts(place) else {
            continue;
        };
        for alert in alerts {
            if alert.id.is_empty() || alert.severity < min_severity {
                continue;
            }
            if !seen_this_pass.insert(alert.id.clone()) {
                continue;
            }
            if cache.is_alert_seen(&alert.id) {
                continue;
            }
            // Skip NWS `Update` duplicates when any referenced predecessor was already delivered (#6)
            if alert.references.iter().any(|r| cache.is_alert_seen(r)) {
                cache.mark_alert_seen(&alert.id);
                continue;
            }
            newly.push((place.clone(), alert));
        }
    }
    newly
}
